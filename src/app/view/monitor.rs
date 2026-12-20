//! GPUI rendering and async SSH probe orchestration for the on-demand remote Monitor side panel (R1, R2).

use std::future::Future;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, Div, FontWeight, PathBuilder, Pixels, SharedString, Window,
    canvas, div, point, px,
};
use shellune_core::{SessionId, SessionKind, SessionState};
use shellune_ssh::monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerPrivilege,
    DEFAULT_MONITOR_TIMEOUT, MonitorError, ProcessSignal, container_logs_command,
    container_shell_command, probe_containers, probe_processes, probe_resources,
    remove_container_image, run_container_action, send_process_signal,
};

use super::{SessionSidePanel, ShelluneView};
use crate::app::components::{self, Variant};
use crate::app::copy::{self, monitor_ux::monitor_ux_for};
use crate::app::icons::{self, Icon};
use crate::app::monitor::{
    ContainerSubTab, MonitorConfirm, MonitorFailure, MonitorTab, ProcessSortKey, ResourceViewMode,
    SessionMonitorState, format_bytes, format_rate, format_uptime,
};
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

fn monitor_runtime() -> Result<&'static tokio::runtime::Runtime, MonitorError> {
    static MONITOR_RT: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    match MONITOR_RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("shellune-monitor")
            .enable_all()
            .build()
            .map_err(|error| format!("could not initialize monitor runtime: {error}"))
    }) {
        Ok(rt) => Ok(rt),
        Err(detail) => Err(MonitorError::CommandFailed {
            detail: detail.clone(),
        }),
    }
}

fn spawn_monitor_op<T, Fut>(future: Fut) -> oneshot::Receiver<Result<T, MonitorError>>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, MonitorError>> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            let _ = tx.send(future.await);
        });
    } else {
        match monitor_runtime() {
            Ok(rt) => {
                rt.spawn(async move {
                    let _ = tx.send(future.await);
                });
            }
            Err(err) => {
                let _ = tx.send(Err(err));
            }
        }
    }
    rx
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

const MONITOR_INTERVAL_PRESETS: &[u16] = &[1, 2, 3, 5, 10, 15, 30];

fn next_monitor_interval_secs(current: u16) -> u16 {
    MONITOR_INTERVAL_PRESETS
        .iter()
        .copied()
        .find(|&secs| secs > current)
        .unwrap_or(MONITOR_INTERVAL_PRESETS[0])
}

impl ShelluneView {
    /// Whether `id` is an SSH remote session (eligible for remote monitoring).
    pub(super) fn is_ssh_session(&self, id: SessionId) -> bool {
        self.workspace
            .session(id)
            .is_some_and(|session| matches!(session.kind(), SessionKind::Remote { .. }))
    }

    /// Whether remote monitoring is available for session `id` (SSH session + at least one monitor module enabled).
    pub(super) fn monitor_available_for(&self, id: SessionId) -> bool {
        self.monitor_prefs.any_enabled() && self.is_ssh_session(id)
    }

    /// Whether remote monitoring is available for the currently active session.
    pub(super) fn monitor_available_for_active(&self) -> bool {
        self.active.is_some_and(|id| self.monitor_available_for(id))
    }

    /// Whether the monitor side panel is currently open and drawn beside an SSH terminal.
    pub(super) fn monitor_side_panel_drawn(&self) -> bool {
        self.session_side_panel == Some(SessionSidePanel::Monitor)
            && self.monitor_available_for_active()
            && self.tool.is_none()
            && self.side_panel_context()
            && !self.active.is_some_and(|id| self.files.is_open(id))
    }

    /// Whether `id` currently has an active SSH transport ready for read-only probes.
    fn monitor_session_connected(&self, id: SessionId, cx: &gpui::App) -> bool {
        let Some(session) = self.workspace.session(id) else {
            return false;
        };
        if !matches!(session.state(), SessionState::Connected) {
            return false;
        }
        self.pane_for(id)
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
            .is_some()
    }

    /// Opens the remote monitor side panel for the active SSH session.
    pub(super) fn open_monitor_panel(&mut self, cx: &mut Context<Self>) {
        if !self.monitor_available_for_active() {
            return;
        }
        self.show_side_panel_tab(SessionSidePanel::Monitor, cx);
    }

    /// Prepares monitor UI fields and triggers an initial probe + polling loop when active.
    pub(super) fn monitor_prepare_for_display(&mut self, cx: &mut Context<Self>) {
        self.ensure_monitor_filter_fields(cx);
        if let Some(session_id) = self.active
            && self.is_ssh_session(session_id)
        {
            self.monitor.ensure(session_id, &self.monitor_prefs);
        }
        self.monitor_sync_filter_fields(cx);
        self.monitor_sync_polling(true, cx);
    }

    /// Synchronizes the window-scoped Process and Container filter TextFields with `self.active` (R2).
    pub(super) fn monitor_sync_filter_fields(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active else {
            return;
        };
        if !self.is_ssh_session(session_id) {
            return;
        }
        let (proc_filter, ctr_filter) = self
            .monitor
            .get(session_id)
            .map(|state| (state.process_filter.clone(), state.container_filter.clone()))
            .unwrap_or_default();
        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                if field.text() != proc_filter {
                    field.set_text(proc_filter, cx);
                }
            });
        }
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                if field.text() != ctr_filter {
                    field.set_text(ctr_filter, cx);
                }
            });
        }
    }

    /// Updates Monitor filter fields and polling whenever the active session changes (R1, R2).
    pub(super) fn monitor_on_active_session_changed(&mut self, cx: &mut Context<Self>) {
        if self.session_side_panel == Some(SessionSidePanel::Monitor) {
            self.monitor_sync_filter_fields(cx);
        }
        self.monitor_sync_polling(true, cx);
    }

    /// Safety net called during render so polling always tracks Monitor visibility even when
    /// an external overlay (e.g. Notes, AI, Snippets, or MCP) closes `self.tool`.
    pub(super) fn monitor_reconcile_on_render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_side_panel_drawn() {
            if self.monitor.poll_timer_session.is_some() {
                self.monitor.stop_all_polling();
            }
            return;
        }
        let Some(session_id) = self.active else {
            self.monitor.stop_all_polling();
            return;
        };
        if self.monitor.poll_timer_session == Some(session_id) {
            return;
        }
        let should_poll = self
            .monitor
            .get(session_id)
            .is_none_or(SessionMonitorState::should_poll);
        if should_poll
            && !self.monitor.poll_reconcile_pending
            && self.monitor_session_connected(session_id, cx)
        {
            self.monitor.poll_reconcile_pending = true;
            cx.defer_in(window, |view, _window, cx| {
                view.monitor.poll_reconcile_pending = false;
                view.monitor_sync_polling(true, cx);
            });
        }
    }

    fn ensure_monitor_filter_fields(&mut self, cx: &mut Context<Self>) {
        let ux = monitor_ux_for(self.workspace.locale());
        if self.monitor_process_filter_field.is_none() {
            let field = cx.new(|cx| {
                let mut field = TextField::new(ux.process_filter_placeholder, cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            });
            cx.observe(&field, |view, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(id) = view.active
                    && let Some(state) = view.monitor.get_mut(id)
                    && state.process_filter != text
                {
                    state.process_filter = text;
                    cx.notify();
                }
            })
            .detach();
            self.monitor_process_filter_field = Some(field);
        }
        if self.monitor_container_filter_field.is_none() {
            let field = cx.new(|cx| {
                let mut field = TextField::new(ux.container_filter_placeholder, cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            });
            cx.observe(&field, |view, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(id) = view.active
                    && let Some(state) = view.monitor.get_mut(id)
                    && state.container_filter != text
                {
                    state.container_filter = text;
                    cx.notify();
                }
            })
            .detach();
            self.monitor_container_filter_field = Some(field);
        }
    }

    /// Synchronizes monitor polling with panel visibility, active session, sub-tab, and preferences.
    ///
    /// Guarantees zero probes when disabled, collapsed, on a non-SSH session, paused,
    /// disconnected, or stopped after consecutive failures.
    pub(super) fn monitor_sync_polling(&mut self, immediate: bool, cx: &mut Context<Self>) {
        if !self.monitor_side_panel_drawn() {
            self.monitor.stop_all_polling();
            return;
        }
        let Some(session_id) = self.active else {
            self.monitor.stop_all_polling();
            return;
        };
        self.monitor.cancel_except(Some(session_id));

        if !self.monitor_session_connected(session_id, cx) {
            self.monitor.poll_timer_generation = self.monitor.poll_timer_generation.wrapping_add(1);
            self.monitor.poll_timer_session = None;
            if let Some(state) = self.monitor.get_mut(session_id) {
                state.cancel_in_flight();
            }
            return;
        }

        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        if !state.should_poll() {
            self.monitor.poll_timer_generation = self.monitor.poll_timer_generation.wrapping_add(1);
            self.monitor.poll_timer_session = None;
            return;
        }

        if immediate && !state.in_flight {
            self.monitor_dispatch_probe(session_id, cx);
        }

        self.monitor_schedule_next_tick(session_id, cx);
    }

    fn monitor_schedule_next_tick(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        self.monitor.poll_timer_generation = self.monitor.poll_timer_generation.wrapping_add(1);
        self.monitor.poll_timer_session = Some(session_id);
        let timer_gen = self.monitor.poll_timer_generation;
        let interval = Duration::from_secs(u64::from(self.monitor_prefs.interval_secs()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(interval).await;
            let _ = this.update(cx, |view, cx| {
                if view.monitor.poll_timer_generation != timer_gen {
                    return;
                }
                if !view.monitor_side_panel_drawn() || view.active != Some(session_id) {
                    view.monitor.stop_all_polling();
                    return;
                }
                if !view.monitor_session_connected(session_id, cx) {
                    view.monitor.poll_timer_session = None;
                    if let Some(state) = view.monitor.get_mut(session_id) {
                        state.cancel_in_flight();
                    }
                    return;
                }
                let should_fire = view
                    .monitor
                    .get(session_id)
                    .is_some_and(|state| state.should_poll() && !state.in_flight);
                if should_fire {
                    view.monitor_dispatch_probe(session_id, cx);
                }
                if view
                    .monitor
                    .get(session_id)
                    .is_some_and(SessionMonitorState::should_poll)
                {
                    view.monitor_schedule_next_tick(session_id, cx);
                } else {
                    view.monitor.poll_timer_session = None;
                }
            });
        })
        .detach();
    }

    fn monitor_dispatch_probe(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        if !self.monitor_side_panel_drawn() || self.active != Some(session_id) {
            return;
        }
        let Some(transport) = self
            .pane_for(session_id)
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
        else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        let tab = state.active_tab;
        if !self.monitor_prefs.is_tab_enabled(tab) {
            return;
        }
        let engine_pref = state.engine_pref;
        let privilege = state.privilege;
        let (generation, cancel) = state.begin_probe();
        #[cfg(test)]
        {
            self.monitor.probe_dispatch_count = self.monitor.probe_dispatch_count.saturating_add(1);
        }
        cx.notify();

        match tab {
            MonitorTab::Resources => {
                let rx = spawn_monitor_op(async move {
                    probe_resources(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel)).await
                });
                cx.spawn(async move |this, cx| {
                    let outcome = rx.await;
                    let _ = this.update(cx, |view, cx| {
                        let Some(state) = view.monitor.get_mut(session_id) else {
                            return;
                        };
                        if state.generation != generation
                            || state.active_tab != MonitorTab::Resources
                        {
                            return;
                        }
                        match outcome {
                            Ok(Ok(sample)) => state.apply_resource_sample(sample),
                            Ok(Err(MonitorError::Exec(shellune_ssh::ExecError::Cancelled))) => {
                                state.in_flight = false;
                                state.cancel = None;
                            }
                            Ok(Err(error)) => {
                                state.apply_failure(
                                    MonitorFailure::from_error(&error),
                                    now_unix_ms(),
                                );
                            }
                            Err(_) => {
                                state.apply_failure(
                                    MonitorFailure::Transient("probe channel closed".to_owned()),
                                    now_unix_ms(),
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            MonitorTab::Processes => {
                let rx = spawn_monitor_op(async move {
                    probe_processes(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel)).await
                });
                cx.spawn(async move |this, cx| {
                    let outcome = rx.await;
                    let _ = this.update(cx, |view, cx| {
                        let Some(state) = view.monitor.get_mut(session_id) else {
                            return;
                        };
                        if state.generation != generation
                            || state.active_tab != MonitorTab::Processes
                        {
                            return;
                        }
                        match outcome {
                            Ok(Ok(list)) => state.apply_processes(list),
                            Ok(Err(MonitorError::Exec(shellune_ssh::ExecError::Cancelled))) => {
                                state.in_flight = false;
                                state.cancel = None;
                            }
                            Ok(Err(error)) => {
                                state.apply_failure(
                                    MonitorFailure::from_error(&error),
                                    now_unix_ms(),
                                );
                            }
                            Err(_) => {
                                state.apply_failure(
                                    MonitorFailure::Transient("probe channel closed".to_owned()),
                                    now_unix_ms(),
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            MonitorTab::Containers => {
                let rx = spawn_monitor_op(async move {
                    probe_containers(
                        &transport,
                        engine_pref,
                        privilege,
                        DEFAULT_MONITOR_TIMEOUT,
                        Some(&cancel),
                    )
                    .await
                });
                cx.spawn(async move |this, cx| {
                    let outcome = rx.await;
                    let _ = this.update(cx, |view, cx| {
                        let Some(state) = view.monitor.get_mut(session_id) else {
                            return;
                        };
                        if state.generation != generation
                            || state.active_tab != MonitorTab::Containers
                        {
                            return;
                        }
                        match outcome {
                            Ok(Ok(overview)) => state.apply_containers(overview),
                            Ok(Err(MonitorError::Exec(shellune_ssh::ExecError::Cancelled))) => {
                                state.in_flight = false;
                                state.cancel = None;
                            }
                            Ok(Err(error)) => {
                                state.apply_failure(
                                    MonitorFailure::from_error(&error),
                                    now_unix_ms(),
                                );
                            }
                            Err(_) => {
                                state.apply_failure(
                                    MonitorFailure::Transient("probe channel closed".to_owned()),
                                    now_unix_ms(),
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    // -----------------------------------------------------------------------
    // Preference setters (R1, R2)
    // -----------------------------------------------------------------------

    /// Enables or disables the remote monitoring master switch (R1, R2).
    pub(super) fn set_monitor_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.monitor_prefs.is_enabled() == enabled && self.monitor_prefs.enabled.is_some() {
            return;
        }
        self.monitor_prefs.enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Enables or disables the Resources sub-module (R1).
    pub(super) fn set_monitor_resources_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.resources_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Enables or disables the Processes sub-module (R2).
    pub(super) fn set_monitor_processes_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.processes_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Enables or disables the Containers sub-module (R2).
    pub(super) fn set_monitor_containers_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.containers_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Updates the remote monitor polling interval in seconds (`1..=60`, R1).
    pub(super) fn set_monitor_interval_secs(&mut self, secs: u16, cx: &mut Context<Self>) {
        self.monitor_prefs.set_interval_secs(secs);
        self.monitor_sync_polling(false, cx);
        cx.notify();
    }

    pub(super) fn reconcile_monitor_after_pref_change(&mut self, cx: &mut Context<Self>) {
        self.monitor.reconcile_all(&self.monitor_prefs);
        if !self.monitor_prefs.any_enabled() {
            if self.session_side_panel == Some(SessionSidePanel::Monitor) {
                self.session_side_panel = None;
                self.pane_focus_pending = self.active;
            }
            if self.last_side_panel == SessionSidePanel::Monitor {
                self.last_side_panel = if self.ai_enabled {
                    SessionSidePanel::Ai
                } else {
                    SessionSidePanel::Notes
                };
            }
            self.monitor.stop_all_polling();
        } else {
            self.monitor_sync_polling(true, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // User actions inside Monitor panel
    // -----------------------------------------------------------------------

    pub(super) fn monitor_select_tab(&mut self, tab: MonitorTab, cx: &mut Context<Self>) {
        if !self.monitor_prefs.is_tab_enabled(tab) {
            return;
        }
        let Some(session_id) = self.active else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.select_tab(tab);
        self.monitor_sync_polling(true, cx);
        cx.notify();
    }

    fn monitor_toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.toggle_paused();
        let resumed = !state.paused;
        self.monitor_sync_polling(resumed, cx);
        cx.notify();
    }

    fn monitor_refresh_now(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active else {
            return;
        };
        if !self.monitor_side_panel_drawn() || !self.monitor_session_connected(session_id, cx) {
            return;
        }
        let should_poll = {
            let state = self.monitor.ensure(session_id, &self.monitor_prefs);
            state.retry();
            state.should_poll()
        };
        self.monitor_dispatch_probe(session_id, cx);
        if should_poll {
            self.monitor_schedule_next_tick(session_id, cx);
        }
        cx.notify();
    }

    fn monitor_request_process_signal(
        &mut self,
        session_id: SessionId,
        pid: u32,
        command: String,
        signal: ProcessSignal,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_session_connected(session_id, cx) {
            return;
        }
        if signal.requires_confirmation() {
            let state = self.monitor.ensure(session_id, &self.monitor_prefs);
            state.pending_confirm = Some(MonitorConfirm::ProcessKill { pid, command });
            cx.notify();
            return;
        }
        self.monitor_execute_process_signal(session_id, pid, signal, cx);
    }

    fn monitor_execute_process_signal(
        &mut self,
        session_id: SessionId,
        pid: u32,
        signal: ProcessSignal,
        cx: &mut Context<Self>,
    ) {
        let Some(transport) = self
            .pane_for(session_id)
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
        else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.process_action_busy = true;
        state.process_notice = None;
        cx.notify();

        let rx = spawn_monitor_op(async move {
            send_process_signal(&transport, pid, signal, DEFAULT_MONITOR_TIMEOUT, None).await
        });
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let locale = view.workspace.locale();
                let ux = monitor_ux_for(locale);
                let Some(state) = view.monitor.get_mut(session_id) else {
                    return;
                };
                state.process_action_busy = false;
                match outcome {
                    Ok(Ok(())) => {
                        state.process_notice = Some((
                            Tone::Positive,
                            copy::fill(
                                ux.signal_sent,
                                &[("signal", signal.name()), ("pid", &pid.to_string())],
                            ),
                        ));
                        let refresh = state.active_tab == MonitorTab::Processes;
                        if refresh {
                            view.monitor_dispatch_probe(session_id, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        state.process_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.signal_failed,
                                &[("pid", &pid.to_string()), ("reason", &error.to_string())],
                            ),
                        ));
                    }
                    Err(_) => {
                        state.process_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.signal_failed,
                                &[("pid", &pid.to_string()), ("reason", "channel closed")],
                            ),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_request_container_action(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        action: ContainerAction,
        id: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_session_connected(session_id, cx) {
            return;
        }
        if action.requires_confirmation() {
            let state = self.monitor.ensure(session_id, &self.monitor_prefs);
            state.pending_confirm = Some(MonitorConfirm::ContainerAction {
                engine,
                privilege,
                action,
                id,
                name,
            });
            cx.notify();
            return;
        }
        self.monitor_execute_container_action(session_id, engine, privilege, action, id, name, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_execute_container_action(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        action: ContainerAction,
        id: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(transport) = self
            .pane_for(session_id)
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
        else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.container_action_busy = true;
        state.container_notice = None;
        cx.notify();

        let id_for_op = id.clone();
        let rx = spawn_monitor_op(async move {
            run_container_action(
                &transport,
                engine,
                privilege,
                action,
                &id_for_op,
                DEFAULT_MONITOR_TIMEOUT,
                None,
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                let action_label = match action {
                    ContainerAction::Start => ux.action_start,
                    ContainerAction::Stop => ux.action_stop,
                    ContainerAction::Restart => ux.action_restart,
                    ContainerAction::ForceStop => ux.action_force_stop,
                    ContainerAction::Remove => ux.action_remove,
                };
                let target = if name.is_empty() {
                    id.as_str()
                } else {
                    name.as_str()
                };
                let Some(state) = view.monitor.get_mut(session_id) else {
                    return;
                };
                state.container_action_busy = false;
                match outcome {
                    Ok(Ok(())) => {
                        state.container_notice = Some((
                            Tone::Positive,
                            copy::fill(
                                ux.action_done,
                                &[("action", action_label), ("target", target)],
                            ),
                        ));
                        let refresh = state.active_tab == MonitorTab::Containers;
                        if refresh {
                            view.monitor_dispatch_probe(session_id, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        state.container_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.action_failed,
                                &[
                                    ("action", action_label),
                                    ("target", target),
                                    ("reason", &error.to_string()),
                                ],
                            ),
                        ));
                    }
                    Err(_) => {
                        state.container_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.action_failed,
                                &[
                                    ("action", action_label),
                                    ("target", target),
                                    ("reason", "channel closed"),
                                ],
                            ),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn monitor_execute_image_remove(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        id: String,
        reference: String,
        cx: &mut Context<Self>,
    ) {
        let Some(transport) = self
            .pane_for(session_id)
            .and_then(|pane| pane.read(cx).shared_ssh_transport())
        else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.container_action_busy = true;
        state.container_notice = None;
        cx.notify();

        let id_for_op = id.clone();
        let rx = spawn_monitor_op(async move {
            remove_container_image(
                &transport,
                engine,
                privilege,
                &id_for_op,
                DEFAULT_MONITOR_TIMEOUT,
                None,
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                let Some(state) = view.monitor.get_mut(session_id) else {
                    return;
                };
                state.container_action_busy = false;
                match outcome {
                    Ok(Ok(())) => {
                        state.container_notice = Some((
                            Tone::Positive,
                            copy::fill(
                                ux.action_done,
                                &[("action", ux.action_remove), ("target", &reference)],
                            ),
                        ));
                        let refresh = state.active_tab == MonitorTab::Containers;
                        if refresh {
                            view.monitor_dispatch_probe(session_id, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        state.container_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.action_failed,
                                &[
                                    ("action", ux.action_remove),
                                    ("target", &reference),
                                    ("reason", &error.to_string()),
                                ],
                            ),
                        ));
                    }
                    Err(_) => {
                        state.container_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.action_failed,
                                &[
                                    ("action", ux.action_remove),
                                    ("target", &reference),
                                    ("reason", "channel closed"),
                                ],
                            ),
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn monitor_send_terminal_command(
        &mut self,
        session_id: SessionId,
        command: String,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.pane_for(session_id).cloned() else {
            return;
        };
        let sent = pane.update(cx, |pane, cx| pane.write_block_draft(&command, true, cx));
        if sent {
            self.pane_focus_pending = Some(session_id);
            let ux = monitor_ux_for(self.workspace.locale());
            if let Some(state) = self.monitor.get_mut(session_id) {
                state.container_notice = Some((Tone::Positive, ux.opened_in_terminal.to_owned()));
            }
            cx.notify();
        }
    }

    fn monitor_confirm_proceed(&mut self, session_id: SessionId, cx: &mut Context<Self>) {
        if !self.monitor_session_connected(session_id, cx) {
            if let Some(state) = self.monitor.get_mut(session_id) {
                state.pending_confirm = None;
            }
            cx.notify();
            return;
        }
        let confirm = self
            .monitor
            .get_mut(session_id)
            .and_then(|state| state.pending_confirm.take());
        let Some(confirm) = confirm else {
            return;
        };
        match confirm {
            MonitorConfirm::ProcessKill { pid, .. } => {
                self.monitor_execute_process_signal(session_id, pid, ProcessSignal::Kill, cx);
            }
            MonitorConfirm::ContainerAction {
                engine,
                privilege,
                action,
                id,
                name,
            } => {
                self.monitor_execute_container_action(
                    session_id, engine, privilege, action, id, name, cx,
                );
            }
            MonitorConfirm::ImageRemove {
                engine,
                privilege,
                id,
                reference,
            } => {
                self.monitor_execute_image_remove(session_id, engine, privilege, id, reference, cx);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    /// Renders the docked or narrow-window Monitor side panel.
    pub(super) fn monitor_side_panel(&mut self, cx: &mut Context<Self>) -> Div {
        self.ensure_monitor_filter_fields(cx);
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);

        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(ux.process_filter_placeholder, cx);
            });
        }
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(ux.container_filter_placeholder, cx);
            });
        }

        let header = self.side_panel_header(SessionSidePanel::Monitor, cx);
        let Some(session_id) = self.active.filter(|id| self.is_ssh_session(*id)) else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .size_full()
                .min_w_0()
                .min_h_0()
                .bg(theme::swatch(palette::SURFACE))
                .debug_selector(|| "monitor.side_panel".to_owned())
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .p(metrics.scale(spacing::BASE))
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(ux.ssh_only_hint),
                );
        };

        let connected = self.monitor_session_connected(session_id, cx);
        let enabled_tabs = self.monitor_prefs.enabled_tabs();
        let interval_secs = self.monitor_prefs.interval_secs();
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        let active_tab = state.active_tab;
        let paused = state.paused;
        let in_flight = state.in_flight;
        let pending_confirm = state.pending_confirm.clone();

        let sub_bar = self.monitor_sub_tab_bar(
            &enabled_tabs,
            active_tab,
            paused,
            in_flight,
            connected,
            interval_secs,
            metrics,
            cx,
        );

        let body: gpui::AnyElement = match active_tab {
            MonitorTab::Resources => self
                .monitor_resources_view(session_id, connected, metrics, cx)
                .into_any_element(),
            MonitorTab::Processes => self
                .monitor_processes_view(session_id, connected, metrics, cx)
                .into_any_element(),
            MonitorTab::Containers => self
                .monitor_containers_view(session_id, connected, metrics, cx)
                .into_any_element(),
        };

        let mut panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(|| "monitor.side_panel".to_owned())
            .child(header)
            .child(sub_bar);

        if let Some(confirm) = pending_confirm {
            panel =
                panel.child(self.monitor_confirm_bar(session_id, &confirm, connected, metrics, cx));
        }

        panel.child(body)
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_sub_tab_bar(
        &self,
        enabled_tabs: &[MonitorTab],
        active_tab: MonitorTab,
        paused: bool,
        in_flight: bool,
        connected: bool,
        interval_secs: u16,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let mut tabs = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.tabs".to_owned());

        for &tab in enabled_tabs {
            let active = tab == active_tab;
            let label = match tab {
                MonitorTab::Resources => ux.tab_resources,
                MonitorTab::Processes => ux.tab_processes,
                MonitorTab::Containers => ux.tab_containers,
            };
            let sel = format!("monitor.tab.{}", tab.id());
            let mut btn = div()
                .id(SharedString::from(sel.clone()))
                .debug_selector(move || sel.clone())
                .flex_none()
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .child(label);
            if active {
                btn = btn
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                btn = btn
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_select_tab(tab, cx);
                    }));
            }
            tabs = tabs.child(btn);
        }

        let interval_text = copy::fill(
            ux.settings_interval_unit,
            &[("secs", &interval_secs.to_string())],
        );
        let pause_btn =
            components::icon_only_button(if paused { Icon::Play } else { Icon::Stop }, metrics)
                .id("monitor.pause")
                .debug_selector(|| "monitor.pause".to_owned())
                .tooltip(components::tooltip(if paused {
                    ux.resume
                } else {
                    ux.pause
                }))
                .when(!connected, |b| b.opacity(0.45).cursor_default())
                .when(connected, |b| {
                    b.on_click(cx.listener(|view, _, _, cx| view.monitor_toggle_pause(cx)))
                });

        let refresh_btn = components::icon_only_button(Icon::Refresh, metrics)
            .id("monitor.refresh")
            .debug_selector(|| "monitor.refresh".to_owned())
            .tooltip(components::tooltip(if in_flight {
                ux.loading
            } else {
                ux.refresh_now
            }))
            .when(!connected, |b| b.opacity(0.45).cursor_default())
            .when(connected, |b| {
                b.on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx)))
            });

        let interval_badge: gpui::AnyElement = if paused {
            div()
                .px(metrics.scale(spacing::HAIRLINE))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(SharedString::from(ux.paused_badge))
                .into_any_element()
        } else {
            let next_secs = next_monitor_interval_secs(interval_secs);
            div()
                .id("monitor.interval")
                .debug_selector(|| "monitor.interval".to_owned())
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .cursor_pointer()
                .tooltip(components::tooltip(ux.settings_interval_label))
                .hover(|s| {
                    s.bg(theme::swatch(palette::SURFACE_HOVER))
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                })
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.set_monitor_interval_secs(next_secs, cx);
                }))
                .child(SharedString::from(interval_text))
                .into_any_element()
        };

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .child(tabs)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(interval_badge)
                    .child(pause_btn)
                    .child(refresh_btn),
            )
    }

    fn monitor_confirm_bar(
        &self,
        session_id: SessionId,
        confirm: &MonitorConfirm,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let (title, body, action_label) = match confirm {
            MonitorConfirm::ProcessKill { pid, command } => (
                copy::fill(ux.confirm_kill_title, &[("pid", &pid.to_string())]),
                copy::fill(ux.confirm_kill_body, &[("command", command.as_str())]),
                ux.confirm_kill_action,
            ),
            MonitorConfirm::ContainerAction {
                action: ContainerAction::ForceStop,
                id,
                name,
                ..
            } => (
                copy::fill(
                    ux.confirm_force_stop_title,
                    &[(
                        "name",
                        if name.is_empty() {
                            id.as_str()
                        } else {
                            name.as_str()
                        },
                    )],
                ),
                copy::fill(ux.confirm_force_stop_body, &[("id", id.as_str())]),
                ux.confirm_proceed,
            ),
            MonitorConfirm::ContainerAction { id, name, .. } => (
                copy::fill(
                    ux.confirm_remove_container_title,
                    &[(
                        "name",
                        if name.is_empty() {
                            id.as_str()
                        } else {
                            name.as_str()
                        },
                    )],
                ),
                copy::fill(ux.confirm_remove_container_body, &[("id", id.as_str())]),
                ux.confirm_proceed,
            ),
            MonitorConfirm::ImageRemove { id, reference, .. } => (
                copy::fill(
                    ux.confirm_remove_image_title,
                    &[("name", reference.as_str())],
                ),
                copy::fill(ux.confirm_remove_image_body, &[("id", id.as_str())]),
                ux.confirm_proceed,
            ),
        };

        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .mx(metrics.scale(spacing::SNUG))
            .mt(metrics.scale(spacing::TIGHT))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::DANGER))
            .bg(theme::swatch(palette::DANGER_TINT))
            .debug_selector(|| "monitor.confirm".to_owned())
            .child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(title),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(body),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        components::compact_button(ux.confirm_cancel, Variant::Secondary, metrics)
                            .id("monitor.confirm.cancel")
                            .debug_selector(|| "monitor.confirm.cancel".to_owned())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(state) = view.monitor.get_mut(session_id) {
                                    state.pending_confirm = None;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        components::compact_button(action_label, Variant::Danger, metrics)
                            .id("monitor.confirm.proceed")
                            .debug_selector(|| "monitor.confirm.proceed".to_owned())
                            .when(!connected, |b| b.opacity(0.45).cursor_default())
                            .when(connected, |b| {
                                b.on_click(cx.listener(move |view, _, _, cx| {
                                    view.monitor_confirm_proceed(session_id, cx);
                                }))
                            }),
                    ),
            )
    }

    fn monitor_error_card(
        &self,
        session_id: SessionId,
        failure: &MonitorFailure,
        polling_stopped: bool,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let (title, detail, offer_sudo) = match failure {
            MonitorFailure::Unsupported(reason) => {
                (ux.unsupported_title.to_owned(), reason.clone(), false)
            }
            MonitorFailure::EngineNotFound(_) => {
                (ux.container_engine_missing.to_owned(), String::new(), false)
            }
            MonitorFailure::PermissionDenied {
                engine,
                privilege,
                detail,
            } => {
                let priv_label = match privilege {
                    ContainerPrivilege::CurrentUser => ux.privilege_user,
                    ContainerPrivilege::Sudo => ux.privilege_sudo,
                };
                (
                    copy::fill(
                        ux.container_permission_denied,
                        &[("engine", engine.cli_name()), ("privilege", priv_label)],
                    ),
                    detail.clone(),
                    *privilege == ContainerPrivilege::CurrentUser,
                )
            }
            MonitorFailure::DaemonUnavailable { engine, detail } => (
                copy::fill(
                    ux.container_daemon_unavailable,
                    &[("engine", engine.cli_name()), ("detail", detail.as_str())],
                ),
                String::new(),
                false,
            ),
            MonitorFailure::Transient(reason) => (
                if polling_stopped {
                    ux.polling_stopped_title.to_owned()
                } else {
                    ux.polling_stopped_hint.to_owned()
                },
                reason.clone(),
                false,
            ),
        };

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if connected {
            actions = actions.child(
                components::compact_button(ux.retry, Variant::Secondary, metrics)
                    .id("monitor.retry")
                    .debug_selector(|| "monitor.retry".to_owned())
                    .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx))),
            );
            if offer_sudo {
                actions = actions.child(
                    components::compact_button(ux.privilege_sudo, Variant::Secondary, metrics)
                        .id("monitor.containers.switch_sudo")
                        .debug_selector(|| "monitor.containers.switch_sudo".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let state = view.monitor.ensure(session_id, &view.monitor_prefs);
                            state.privilege = ContainerPrivilege::Sudo;
                            state.retry();
                            view.monitor_sync_polling(true, cx);
                            cx.notify();
                        })),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::WARNING))
            .bg(theme::swatch(palette::WARNING_TINT))
            .debug_selector(|| "monitor.error".to_owned())
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(title),
            )
            .when(!detail.is_empty(), |card| {
                card.child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(detail),
                )
            })
            .child(actions)
    }

    // -----------------------------------------------------------------------
    // Resources Tab (R1)
    // -----------------------------------------------------------------------

    fn monitor_resources_view(
        &self,
        session_id: SessionId,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let state = self.monitor.get(session_id);
        let mode = state.map(|s| s.resource_view).unwrap_or_default();

        let mode_bar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .p(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::MEDIUM))
                    .bg(theme::swatch(palette::SEGMENT_TRACK))
                    .child(self.monitor_mode_pill(
                        "monitor.resources.overview",
                        ux.view_overview,
                        mode == ResourceViewMode::Overview,
                        metrics,
                        cx,
                        move |view, cx| {
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.resource_view = ResourceViewMode::Overview;
                            cx.notify();
                        },
                    ))
                    .child(self.monitor_mode_pill(
                        "monitor.resources.trends",
                        ux.view_trends,
                        mode == ResourceViewMode::Trend,
                        metrics,
                        cx,
                        move |view, cx| {
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.resource_view = ResourceViewMode::Trend;
                            cx.notify();
                        },
                    )),
            )
            .when_some(
                state.map(|s| s.sampler.history().len()).filter(|n| *n > 0),
                |bar, count| {
                    bar.child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(copy::fill(
                                ux.trend_samples,
                                &[("count", &count.to_string())],
                            )),
                    )
                },
            );

        let mut content = div()
            .id("monitor.resources.scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.resources".to_owned())
            .child(mode_bar);

        if !connected {
            content = content.child(monitor_disconnected_card(ux, metrics));
        }

        if let Some(st) = state
            && let Some(failure) = st.last_error.as_ref()
        {
            content = content.child(self.monitor_error_card(
                session_id,
                failure,
                st.polling_stopped,
                connected,
                metrics,
                cx,
            ));
        }

        let Some(st) = state else {
            return content;
        };

        match mode {
            ResourceViewMode::Overview => {
                if let Some(snap) = st.latest_resource.as_ref() {
                    content = content
                        .child(monitor_host_card(&snap.host, locale, ux, metrics))
                        .child(monitor_cpu_card(snap.cpu_percent, ux, metrics))
                        .child(monitor_memory_card(snap.memory, snap.swap, ux, metrics))
                        .child(self.monitor_disk_card(
                            session_id,
                            &snap.disks,
                            st.selected_disk_mount.as_deref(),
                            ux,
                            metrics,
                            cx,
                        ))
                        .child(self.monitor_net_card(
                            session_id,
                            &snap.net,
                            st.selected_net_iface.as_deref(),
                            ux,
                            metrics,
                            cx,
                        ));
                } else if connected && st.last_error.is_none() {
                    content = content.child(
                        div()
                            .p(metrics.scale(spacing::SNUG))
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.loading),
                    );
                }
            }
            ResourceViewMode::Trend => {
                if st.sampler.history().is_empty() {
                    content = content.child(
                        div()
                            .p(metrics.scale(spacing::SNUG))
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child(ux.trend_empty),
                    );
                } else {
                    let cpu_series = st.cpu_trend();
                    let mem_series = st.memory_trend();
                    let cpu_cur = cpu_series
                        .iter()
                        .rev()
                        .find_map(|v| *v)
                        .map(|v| format!("{v:.1}%"))
                        .unwrap_or_else(|| ux.metric_unavailable.to_owned());
                    let mem_cur = mem_series
                        .iter()
                        .rev()
                        .find_map(|v| *v)
                        .map(|v| format!("{v:.1}%"))
                        .unwrap_or_else(|| ux.metric_unavailable.to_owned());

                    content = content
                        .child(monitor_percent_trend_card(
                            ux.cpu_label,
                            cpu_cur,
                            cpu_series,
                            theme::swatch(palette::ACCENT),
                            metrics,
                        ))
                        .child(monitor_percent_trend_card(
                            ux.memory_label,
                            mem_cur,
                            mem_series,
                            theme::swatch(palette::POSITIVE),
                            metrics,
                        ));

                    if let Some(snap) = st.latest_resource.as_ref()
                        && !snap.disks.is_empty()
                    {
                        let disk_series = st.selected_disk_trend();
                        let disk_cur = disk_series
                            .iter()
                            .rev()
                            .find_map(|v| *v)
                            .map(|v| format!("{v:.1}%"))
                            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
                        let disk_title = format!(
                            "{} ({})",
                            ux.disk_label,
                            st.selected_disk_mount.as_deref().unwrap_or("/")
                        );
                        content = content.child(
                            monitor_percent_trend_card(
                                &disk_title,
                                disk_cur,
                                disk_series,
                                theme::swatch(palette::WARNING),
                                metrics,
                            )
                            .child(self.monitor_disk_selector(
                                session_id,
                                &snap.disks,
                                st.selected_disk_mount.as_deref(),
                                metrics,
                                cx,
                            )),
                        );
                    }

                    if let Some(snap) = st.latest_resource.as_ref()
                        && !snap.net.is_empty()
                    {
                        let (rx_series, tx_series) = st.selected_net_trends();
                        let rx_cur = format_rate(rx_series.iter().rev().find_map(|v| *v));
                        let tx_cur = format_rate(tx_series.iter().rev().find_map(|v| *v));
                        let net_title = format!(
                            "{} ({})",
                            ux.network_label,
                            st.selected_net_iface.as_deref().unwrap_or("")
                        );
                        content = content.child(
                            monitor_net_trend_card(
                                &net_title,
                                format!("{} {rx_cur} · {} {tx_cur}", ux.net_rx, ux.net_tx),
                                rx_series,
                                tx_series,
                                metrics,
                            )
                            .child(self.monitor_net_selector(
                                session_id,
                                &snap.net,
                                st.selected_net_iface.as_deref(),
                                metrics,
                                cx,
                            )),
                        );
                    }
                }
            }
        }

        content
    }

    fn monitor_mode_pill(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
        on_pick: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<Div> {
        let mut pill = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .text_size(metrics.caption_size())
            .cursor_pointer()
            .child(label);
        if active {
            pill = pill
                .bg(theme::swatch(palette::SEGMENT_THUMB))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_PRIMARY));
        } else {
            pill = pill
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                .on_click(cx.listener(move |view, _, _, cx| on_pick(view, cx)));
        }
        pill
    }

    fn monitor_disk_selector(
        &self,
        session_id: SessionId,
        disks: &[shellune_ssh::monitor::DiskMountUsage],
        selected: Option<&str>,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for (idx, disk) in disks.iter().enumerate() {
            let is_selected = selected == Some(disk.mount_point.as_str());
            let mount = disk.mount_point.clone();
            let sel = format!("monitor.disk.mount.{idx}");
            row = row.child(
                div()
                    .id(SharedString::from(sel.clone()))
                    .debug_selector(move || sel.clone())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(if is_selected {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(if is_selected {
                        palette::ACCENT_TINT
                    } else {
                        palette::CANVAS
                    }))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(if is_selected {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_disk_mount = Some(mount.clone());
                        cx.notify();
                    }))
                    .child(disk.mount_point.clone()),
            );
        }
        row
    }

    fn monitor_disk_card(
        &self,
        session_id: SessionId,
        disks: &[shellune_ssh::monitor::DiskMountUsage],
        selected: Option<&str>,
        ux: &copy::monitor_ux::MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = monitor_card(metrics);
        let active = selected
            .and_then(|m| disks.iter().find(|d| d.mount_point == m))
            .or_else(|| disks.first());
        let value = active
            .map(|d| format!("{:.1}%", d.usage_percent))
            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
        card = card.child(monitor_card_header(ux.disk_label, value, metrics));
        if disks.is_empty() {
            return card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.no_disks),
            );
        }
        if disks.len() > 1 {
            card = card.child(self.monitor_disk_selector(session_id, disks, selected, metrics, cx));
        }
        if let Some(d) = active {
            card = card
                .child(monitor_progress_bar(
                    d.usage_percent,
                    theme::swatch(palette::WARNING),
                    metrics,
                ))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(format!(
                            "{} · {} / {}",
                            d.mount_point,
                            format_bytes(d.used_bytes),
                            format_bytes(d.total_bytes)
                        )),
                );
        }
        card
    }

    fn monitor_net_selector(
        &self,
        session_id: SessionId,
        ifaces: &[shellune_ssh::monitor::NetInterfaceRate],
        selected: Option<&str>,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for (idx, iface) in ifaces.iter().enumerate() {
            let is_selected = selected == Some(iface.name.as_str());
            let name = iface.name.clone();
            let sel = format!("monitor.net.iface.{idx}");
            row = row.child(
                div()
                    .id(SharedString::from(sel.clone()))
                    .debug_selector(move || sel.clone())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(if is_selected {
                        palette::ACCENT
                    } else {
                        palette::BORDER
                    }))
                    .bg(theme::swatch(if is_selected {
                        palette::ACCENT_TINT
                    } else {
                        palette::CANVAS
                    }))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(if is_selected {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_net_iface = Some(name.clone());
                        cx.notify();
                    }))
                    .child(iface.name.clone()),
            );
        }
        row
    }

    fn monitor_net_card(
        &self,
        session_id: SessionId,
        ifaces: &[shellune_ssh::monitor::NetInterfaceRate],
        selected: Option<&str>,
        ux: &copy::monitor_ux::MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = monitor_card(metrics);
        let active = selected
            .and_then(|n| ifaces.iter().find(|i| i.name == n))
            .or_else(|| ifaces.first());
        let label_right = active
            .map(|n| n.name.clone())
            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
        card = card.child(monitor_card_header(ux.network_label, label_right, metrics));
        if ifaces.is_empty() {
            return card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.no_interfaces),
            );
        }
        if ifaces.len() > 1 {
            card = card.child(self.monitor_net_selector(session_id, ifaces, selected, metrics, cx));
        }
        if let Some(net) = active {
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(metrics.caption_size())
                        .child(
                            div()
                                .text_color(theme::swatch(palette::ACCENT))
                                .child(format!(
                                    "{} {}",
                                    ux.net_rx,
                                    format_rate(net.rx_bytes_per_sec)
                                )),
                        )
                        .child(
                            div()
                                .text_color(theme::swatch(palette::POSITIVE))
                                .child(format!(
                                    "{} {}",
                                    ux.net_tx,
                                    format_rate(net.tx_bytes_per_sec)
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(format!(
                            "{}: {} {} · {} {}",
                            ux.net_total,
                            ux.net_rx,
                            format_bytes(net.rx_bytes_total),
                            ux.net_tx,
                            format_bytes(net.tx_bytes_total)
                        )),
                );
        }
        card
    }

    // -----------------------------------------------------------------------
    // Processes Tab (R2)
    // -----------------------------------------------------------------------

    fn monitor_processes_view(
        &self,
        session_id: SessionId,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let sort_key = state.map(|s| s.process_sort_key).unwrap_or_default();
        let sort_desc = state.is_none_or(|s| s.process_sort_desc);
        let selected_pid = state.and_then(|s| s.selected_pid);
        let action_busy = state.is_some_and(|s| s.process_action_busy);

        let mut sort_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for key in ProcessSortKey::ALL {
            let active = key == sort_key;
            let arrow = if active {
                if sort_desc { " ↓" } else { " ↑" }
            } else {
                ""
            };
            let label = match key {
                ProcessSortKey::Cpu => ux.sort_cpu,
                ProcessSortKey::Mem => ux.sort_mem,
                ProcessSortKey::Pid => ux.sort_pid,
                ProcessSortKey::Name => ux.sort_name,
            };
            let sel = format!("monitor.processes.sort.{}", key.id());
            sort_bar = sort_bar.child(
                div()
                    .id(SharedString::from(sel.clone()))
                    .debug_selector(move || sel.clone())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::CANVAS
                    }))
                    .text_size(metrics.caption_size())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme::swatch(if active {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.toggle_process_sort(key);
                        cx.notify();
                    }))
                    .child(format!("{label}{arrow}")),
            );
        }

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.processes".to_owned());

        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            root = root.child(
                div()
                    .flex_none()
                    .debug_selector(|| "monitor.processes.filter".to_owned())
                    .child(field.clone()),
            );
        }

        root = root.child(sort_bar);

        if !connected {
            root = root.child(monitor_disconnected_card(ux, metrics));
        }

        if let Some(st) = state {
            if let Some(failure) = st.last_error.as_ref() {
                root = root.child(self.monitor_error_card(
                    session_id,
                    failure,
                    st.polling_stopped,
                    connected,
                    metrics,
                    cx,
                ));
            }
            if let Some((tone, msg)) = st.process_notice.as_ref() {
                root = root.child(monitor_notice_strip(*tone, msg, metrics));
            }

            let filtered = st.filtered_processes();
            let total = st.processes.len();
            let shown = filtered.len();
            root = root.child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(copy::fill(
                        ux.process_count,
                        &[("shown", &shown.to_string()), ("total", &total.to_string())],
                    )),
            );

            let mut list = div()
                .id("monitor.processes.list")
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .gap(metrics.scale(spacing::HAIRLINE));

            if filtered.is_empty() {
                list = list.child(
                    div()
                        .py(metrics.scale(spacing::BASE))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(if st.in_flight && total == 0 {
                            ux.loading
                        } else {
                            ux.process_empty
                        }),
                );
            } else {
                for proc in filtered.into_iter().take(200) {
                    let pid = proc.pid;
                    let is_selected = selected_pid == Some(pid);
                    let cpu_text = proc
                        .cpu_percent
                        .map(|v| format!("{v:.1}%"))
                        .unwrap_or_else(|| "—".to_owned());
                    let mem_text = proc
                        .mem_percent
                        .map(|v| format!("{v:.1}%"))
                        .unwrap_or_else(|| "—".to_owned());
                    let cmd_line = proc.command_line.clone();
                    let cmd_for_copy = cmd_line.clone();
                    let cmd_for_kill = cmd_line.clone();

                    let mut card = div()
                        .flex()
                        .flex_col()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .p(metrics.scale(spacing::TIGHT))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(if is_selected {
                            palette::ACCENT
                        } else {
                            palette::BORDER
                        }))
                        .bg(theme::swatch(if is_selected {
                            palette::ACCENT_TINT
                        } else {
                            palette::CANVAS
                        }))
                        .child(
                            div()
                                .id(SharedString::from(format!("monitor.process.{pid}")))
                                .debug_selector(move || format!("monitor.process.{pid}"))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(metrics.scale(spacing::TIGHT))
                                .cursor_pointer()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                    st.selected_pid = if st.selected_pid == Some(pid) {
                                        None
                                    } else {
                                        Some(pid)
                                    };
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .child(
                                            div()
                                                .flex_none()
                                                .text_size(metrics.caption_size())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                                .child(pid.to_string()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(metrics.caption_size())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(proc.command.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(cpu_text)
                                        .child(mem_text),
                                ),
                        );

                    if is_selected {
                        let rss_text = proc
                            .rss_kib
                            .map(|kib| format_bytes(kib.saturating_mul(1024)))
                            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
                        let meta = format!(
                            "{}: {} · {}: {} · {}: {} · {}: {}",
                            ux.process_user,
                            proc.user,
                            ux.process_state,
                            proc.state,
                            ux.process_rss,
                            rss_text,
                            ux.process_elapsed,
                            proc.elapsed.as_deref().unwrap_or("—")
                        );
                        let can_act = connected && !action_busy;
                        let mut signal_row = div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .child(
                                components::compact_button(
                                    ux.copy_pid,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id(SharedString::from(format!(
                                    "monitor.process.copy_pid.{pid}"
                                )))
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            pid.to_string(),
                                        ));
                                        view.mark_copied_feedback("monitor.pid", cx);
                                    },
                                )),
                            )
                            .child(
                                components::compact_button(
                                    ux.copy_command,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id(SharedString::from(format!(
                                    "monitor.process.copy_cmd.{pid}"
                                )))
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            cmd_for_copy.clone(),
                                        ));
                                        view.mark_copied_feedback("monitor.cmd", cx);
                                    },
                                )),
                            );

                        for sig in [
                            ProcessSignal::Term,
                            ProcessSignal::Hup,
                            ProcessSignal::Stop,
                            ProcessSignal::Cont,
                            ProcessSignal::Kill,
                        ] {
                            let variant = if sig == ProcessSignal::Kill {
                                Variant::Danger
                            } else {
                                Variant::Secondary
                            };
                            let cmd_clone = cmd_for_kill.clone();
                            let sel =
                                format!("monitor.process.sig.{}", sig.name().to_ascii_lowercase());
                            let mut btn = components::compact_button(sig.name(), variant, metrics)
                                .id(SharedString::from(format!("{sel}.{pid}")))
                                .debug_selector(move || sel.clone());
                            if can_act {
                                btn = btn.on_click(cx.listener(move |view, _, _, cx| {
                                    view.monitor_request_process_signal(
                                        session_id,
                                        pid,
                                        cmd_clone.clone(),
                                        sig,
                                        cx,
                                    );
                                }));
                            } else {
                                btn = btn.opacity(0.45).cursor_default();
                            }
                            signal_row = signal_row.child(btn);
                        }

                        card = card
                            .child(
                                div()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(meta),
                            )
                            .child(
                                div()
                                    .whitespace_normal()
                                    .p(metrics.scale(spacing::HAIRLINE))
                                    .rounded(px(radius::SMALL))
                                    .bg(theme::swatch(palette::SURFACE))
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(cmd_line),
                            )
                            .child(signal_row);
                    }

                    list = list.child(card);
                }
            }

            root = root.child(list);
        }

        root
    }

    // -----------------------------------------------------------------------
    // Containers Tab (R2)
    // -----------------------------------------------------------------------

    fn monitor_containers_view(
        &self,
        session_id: SessionId,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let engine_pref = state.map(|s| s.engine_pref).unwrap_or_default();
        let privilege = state.map(|s| s.privilege).unwrap_or_default();
        let sub_tab = state.map(|s| s.container_sub_tab).unwrap_or_default();
        let action_busy = state.is_some_and(|s| s.container_action_busy);

        let engine_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Auto,
                        ux.engine_auto,
                        engine_pref == ContainerEnginePreference::Auto,
                        "monitor.containers.engine.auto",
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Docker,
                        ux.engine_docker,
                        engine_pref == ContainerEnginePreference::Docker,
                        "monitor.containers.engine.docker",
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Podman,
                        ux.engine_podman,
                        engine_pref == ContainerEnginePreference::Podman,
                        "monitor.containers.engine.podman",
                        metrics,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("monitor.containers.priv.group")
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .tooltip(components::tooltip(ux.privilege_hint))
                    .child(self.monitor_priv_chip(
                        session_id,
                        ContainerPrivilege::CurrentUser,
                        ux.privilege_user,
                        privilege == ContainerPrivilege::CurrentUser,
                        "monitor.containers.priv.user",
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_priv_chip(
                        session_id,
                        ContainerPrivilege::Sudo,
                        ux.privilege_sudo,
                        privilege == ContainerPrivilege::Sudo,
                        "monitor.containers.priv.sudo",
                        metrics,
                        cx,
                    )),
            );

        let mut sub_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for tab in ContainerSubTab::ALL {
            let active = tab == sub_tab;
            let label = match tab {
                ContainerSubTab::Containers => ux.sub_containers,
                ContainerSubTab::Images => ux.sub_images,
                ContainerSubTab::Networks => ux.sub_networks,
                ContainerSubTab::Volumes => ux.sub_volumes,
            };
            let sel = format!("monitor.containers.sub.{}", tab.id());
            sub_bar = sub_bar.child(
                div()
                    .id(SharedString::from(sel.clone()))
                    .debug_selector(move || sel.clone())
                    .px(metrics.scale(spacing::TIGHT))
                    .py(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(if active {
                        palette::ACCENT_TINT
                    } else {
                        palette::CANVAS
                    }))
                    .text_size(metrics.caption_size())
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme::swatch(if active {
                        palette::ACCENT_ON_TINT
                    } else {
                        palette::TEXT_SECONDARY
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.container_sub_tab = tab;
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.containers".to_owned())
            .child(engine_bar)
            .child(sub_bar);

        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            root = root.child(
                div()
                    .flex_none()
                    .debug_selector(|| "monitor.containers.filter".to_owned())
                    .child(field.clone()),
            );
        }

        if !connected {
            root = root.child(monitor_disconnected_card(ux, metrics));
        }

        let Some(st) = state else {
            return root;
        };

        if let Some(failure) = st.last_error.as_ref() {
            root = root.child(self.monitor_error_card(
                session_id,
                failure,
                st.polling_stopped,
                connected,
                metrics,
                cx,
            ));
        }
        if let Some((tone, msg)) = st.container_notice.as_ref() {
            root = root.child(monitor_notice_strip(*tone, msg, metrics));
        }

        let mut list = div()
            .id("monitor.containers.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HAIRLINE));

        let Some(overview) = st.container_overview.as_ref() else {
            if connected && st.last_error.is_none() {
                list = list.child(
                    div()
                        .py(metrics.scale(spacing::BASE))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(ux.loading),
                );
            }
            return root.child(list);
        };

        let engine = overview.engine;
        let active_priv = overview.privilege;
        let can_act = connected && !action_busy;

        match sub_tab {
            ContainerSubTab::Containers => {
                let items = st.filtered_containers();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                } else {
                    for item in items {
                        let running = item.state == "running";
                        let cid = item.id.clone();
                        let cname = if item.name.is_empty() {
                            item.id.clone()
                        } else {
                            item.name.clone()
                        };
                        let mut actions = div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(metrics.scale(spacing::HAIRLINE));

                        let logs_cid = cid.clone();
                        let shell_cid = cid.clone();
                        actions = actions.child(
                            components::compact_button(ux.action_logs, Variant::Secondary, metrics)
                                .id(SharedString::from(format!("monitor.ctr.logs.{cid}")))
                                .when(!connected, |b| b.opacity(0.45).cursor_default())
                                .when(connected, |b| {
                                    b.on_click(cx.listener(move |view, _, _, cx| {
                                        if let Ok(cmd) = container_logs_command(
                                            engine,
                                            active_priv,
                                            &logs_cid,
                                            200,
                                            true,
                                        ) {
                                            view.monitor_send_terminal_command(session_id, cmd, cx);
                                        }
                                    }))
                                }),
                        );
                        if running {
                            actions = actions.child(
                                components::compact_button(
                                    ux.action_shell,
                                    Variant::Secondary,
                                    metrics,
                                )
                                .id(SharedString::from(format!("monitor.ctr.shell.{cid}")))
                                .when(!connected, |b| b.opacity(0.45).cursor_default())
                                .when(connected, |b| {
                                    b.on_click(cx.listener(move |view, _, _, cx| {
                                        if let Ok(cmd) = container_shell_command(
                                            engine,
                                            active_priv,
                                            &shell_cid,
                                            None,
                                        ) {
                                            view.monitor_send_terminal_command(session_id, cmd, cx);
                                        }
                                    }))
                                }),
                            );
                        }

                        let lifecycle: Vec<(ContainerAction, &'static str, Variant)> = if running {
                            vec![
                                (ContainerAction::Stop, ux.action_stop, Variant::Secondary),
                                (
                                    ContainerAction::Restart,
                                    ux.action_restart,
                                    Variant::Secondary,
                                ),
                                (
                                    ContainerAction::ForceStop,
                                    ux.action_force_stop,
                                    Variant::Danger,
                                ),
                                (ContainerAction::Remove, ux.action_remove, Variant::Danger),
                            ]
                        } else {
                            vec![
                                (ContainerAction::Start, ux.action_start, Variant::Secondary),
                                (ContainerAction::Remove, ux.action_remove, Variant::Danger),
                            ]
                        };

                        for (act, label, variant) in lifecycle {
                            let act_cid = cid.clone();
                            let act_cname = cname.clone();
                            let act_tag = format!("{act:?}").to_ascii_lowercase();
                            let mut btn = components::compact_button(label, variant, metrics)
                                .id(SharedString::from(format!("monitor.ctr.{act_tag}.{cid}")))
                                .debug_selector(move || format!("monitor.ctr.{act_tag}"));
                            if can_act {
                                btn = btn.on_click(cx.listener(move |view, _, _, cx| {
                                    view.monitor_request_container_action(
                                        session_id,
                                        engine,
                                        active_priv,
                                        act,
                                        act_cid.clone(),
                                        act_cname.clone(),
                                        cx,
                                    );
                                }));
                            } else {
                                btn = btn.opacity(0.45).cursor_default();
                            }
                            actions = actions.child(btn);
                        }

                        list = list.child(
                            monitor_card(metrics)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(metrics.caption_size())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(cname),
                                        )
                                        .child(components::tag(item.state.clone(), metrics)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(format!("{} · {}", item.image, item.status)),
                                )
                                .when(!item.ports.is_empty(), |card| {
                                    card.child(
                                        div()
                                            .truncate()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_MUTED))
                                            .child(item.ports.clone()),
                                    )
                                })
                                .child(actions),
                        );
                    }
                }
            }
            ContainerSubTab::Images => {
                let items = st.filtered_images();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                } else {
                    for img in items {
                        let reference = format!("{}:{}", img.repository, img.tag);
                        let img_id = img.id.clone();
                        let ref_clone = reference.clone();
                        let mut remove_btn =
                            components::compact_button(ux.action_remove, Variant::Danger, metrics)
                                .id(SharedString::from(format!("monitor.img.remove.{img_id}")));
                        if can_act {
                            remove_btn = remove_btn.on_click(cx.listener(move |view, _, _, cx| {
                                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                st.pending_confirm = Some(MonitorConfirm::ImageRemove {
                                    engine,
                                    privilege: active_priv,
                                    id: img_id.clone(),
                                    reference: ref_clone.clone(),
                                });
                                cx.notify();
                            }));
                        } else {
                            remove_btn = remove_btn.opacity(0.45).cursor_default();
                        }
                        list = list.child(
                            monitor_card(metrics)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(metrics.caption_size())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(reference),
                                        )
                                        .child(remove_btn),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(format!(
                                            "{} · {} · {}",
                                            img.id, img.size, img.created
                                        )),
                                ),
                        );
                    }
                }
            }
            ContainerSubTab::Networks => {
                let items = st.filtered_networks();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                } else {
                    for net in items {
                        list = list.child(
                            monitor_card(metrics)
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(net.name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(format!(
                                            "{} · {} · {}",
                                            net.driver, net.scope, net.id
                                        )),
                                ),
                        );
                    }
                }
            }
            ContainerSubTab::Volumes => {
                let items = st.filtered_volumes();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                } else {
                    for vol in items {
                        list = list.child(
                            monitor_card(metrics)
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(vol.name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(format!("{} · {}", vol.driver, vol.mountpoint)),
                                ),
                        );
                    }
                }
            }
        }

        root.child(list)
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_engine_chip(
        &self,
        session_id: SessionId,
        pref: ContainerEnginePreference,
        label: &'static str,
        active: bool,
        selector: &'static str,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(if active {
                palette::ACCENT
            } else {
                palette::BORDER
            }))
            .bg(theme::swatch(if active {
                palette::ACCENT_TINT
            } else {
                palette::CANVAS
            }))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(if active {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_SECONDARY
            }))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                if st.engine_pref != pref {
                    st.engine_pref = pref;
                    st.retry();
                    view.monitor_sync_polling(true, cx);
                    cx.notify();
                }
            }))
            .child(label)
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_priv_chip(
        &self,
        session_id: SessionId,
        privilege: ContainerPrivilege,
        label: &'static str,
        active: bool,
        selector: &'static str,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(selector)
            .debug_selector(move || selector.to_owned())
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(if active {
                palette::ACCENT
            } else {
                palette::BORDER
            }))
            .bg(theme::swatch(if active {
                palette::ACCENT_TINT
            } else {
                palette::CANVAS
            }))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(if active {
                palette::ACCENT_ON_TINT
            } else {
                palette::TEXT_SECONDARY
            }))
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                if st.privilege != privilege {
                    st.privilege = privilege;
                    st.retry();
                    view.monitor_sync_polling(true, cx);
                    cx.notify();
                }
            }))
            .child(label)
    }

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub fn monitor_side_panel_open_for_test(&self) -> bool {
        self.monitor_side_panel_drawn()
    }

    #[cfg(test)]
    pub fn monitor_active_tab_for_test(&self) -> Option<MonitorTab> {
        self.active
            .and_then(|id| self.monitor.get(id))
            .map(|st| st.active_tab)
    }

    #[cfg(test)]
    pub fn monitor_probe_count_for_test(&self) -> usize {
        self.monitor.probe_dispatch_count
    }

    #[cfg(test)]
    pub fn monitor_prefs_for_test(&self) -> &crate::app::monitor::MonitorPrefs {
        &self.monitor_prefs
    }

    #[cfg(test)]
    pub fn monitor_state_mut_for_test(
        &mut self,
        session_id: SessionId,
    ) -> &mut SessionMonitorState {
        self.monitor.ensure(session_id, &self.monitor_prefs)
    }

    #[cfg(test)]
    pub fn monitor_pending_confirm_for_test(&self, session_id: SessionId) -> bool {
        self.monitor
            .get(session_id)
            .is_some_and(|st| st.pending_confirm.is_some())
    }

    #[cfg(test)]
    pub fn monitor_available_for_active_for_test(&self) -> bool {
        self.monitor_available_for_active()
    }

    #[cfg(test)]
    pub fn monitor_poll_timer_session_for_test(&self) -> Option<SessionId> {
        self.monitor.poll_timer_session
    }

    #[cfg(test)]
    pub fn monitor_filter_texts_for_test(&self, cx: &gpui::App) -> (String, String) {
        let proc_text = self
            .monitor_process_filter_field
            .as_ref()
            .map(|f| f.read(cx).text().to_owned())
            .unwrap_or_default();
        let ctr_text = self
            .monitor_container_filter_field
            .as_ref()
            .map(|f| f.read(cx).text().to_owned())
            .unwrap_or_default();
        (proc_text, ctr_text)
    }

    #[cfg(test)]
    pub fn monitor_set_filter_texts_for_test(
        &mut self,
        process_filter: &str,
        container_filter: &str,
        cx: &mut Context<Self>,
    ) {
        self.ensure_monitor_filter_fields(cx);
        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            let text = process_filter.to_owned();
            field.update(cx, |field, cx| field.set_text(text, cx));
        }
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            let text = container_filter.to_owned();
            field.update(cx, |field, cx| field.set_text(text, cx));
        }
    }

    #[cfg(test)]
    pub fn monitor_dispatch_probe_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.monitor_dispatch_probe(session_id, cx);
    }

    #[cfg(test)]
    pub fn monitor_confirm_proceed_for_test(
        &mut self,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        self.monitor_confirm_proceed(session_id, cx);
    }
}

// ---------------------------------------------------------------------------
// Pure rendering helpers
// ---------------------------------------------------------------------------

fn monitor_card(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(metrics.scale(spacing::HAIRLINE))
        .p(metrics.scale(spacing::SNUG))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::CANVAS))
}

fn monitor_card_header(label: &str, value: String, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.scale(spacing::TIGHT))
        .child(
            div()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(value),
        )
}

const MONITOR_PROGRESS_BAR_HEIGHT: f32 = 6.0;

fn monitor_progress_bar(percent: f32, fill: gpui::Rgba, metrics: Metrics) -> Div {
    let clamped = percent.clamp(0.0, 100.0);
    div()
        .w_full()
        .h(metrics.scale(MONITOR_PROGRESS_BAR_HEIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE_HOVER))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(gpui::relative(clamped / 100.0))
                .rounded(px(radius::SMALL))
                .bg(fill),
        )
}

fn monitor_disconnected_card(ux: &copy::monitor_ux::MonitorUxStrings, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(metrics.scale(spacing::HAIRLINE))
        .p(metrics.scale(spacing::SNUG))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::CANVAS))
        .debug_selector(|| "monitor.disconnected".to_owned())
        .child(
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(icons::icon(
                    Icon::AlertTriangle,
                    metrics.small_icon_size(),
                    theme::swatch(palette::WARNING),
                ))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(ux.disconnected_title),
                ),
        )
        .child(
            div()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(ux.disconnected_hint),
        )
}

fn monitor_notice_strip(tone: Tone, text: &str, metrics: Metrics) -> Div {
    let (border, bg) = match tone {
        Tone::Danger => (palette::DANGER, palette::DANGER_TINT),
        Tone::Warning => (palette::WARNING, palette::WARNING_TINT),
        Tone::Positive => (palette::POSITIVE, palette::POSITIVE_TINT),
        Tone::Accent => (palette::ACCENT, palette::ACCENT_TINT),
        Tone::Neutral | Tone::Info | Tone::Planned => (palette::BORDER, palette::CANVAS),
    };
    div()
        .flex_none()
        .px(metrics.scale(spacing::SNUG))
        .py(metrics.scale(spacing::HAIRLINE))
        .rounded(px(radius::SMALL))
        .border_1()
        .border_color(theme::swatch(border))
        .bg(theme::swatch(bg))
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(text.to_owned())
}

fn monitor_empty_row(text: &'static str, metrics: Metrics) -> Div {
    div()
        .py(metrics.scale(spacing::BASE))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(text)
}

fn monitor_host_card(
    host: &shellune_ssh::monitor::HostSystemInfo,
    locale: copy::Locale,
    ux: &copy::monitor_ux::MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let mut card = monitor_card(metrics).child(monitor_card_header(
        ux.host_info,
        host.hostname
            .clone()
            .unwrap_or_else(|| ux.metric_unavailable.to_owned()),
        metrics,
    ));
    let mut pairs: Vec<(&str, String)> = Vec::new();
    if let Some(os) = host.os_name.as_ref() {
        pairs.push((ux.os_label, os.clone()));
    }
    if let Some(kernel) = host.kernel.as_ref() {
        let val = match host.arch.as_ref() {
            Some(arch) => format!("{kernel} ({arch})"),
            None => kernel.clone(),
        };
        pairs.push((ux.kernel_label, val));
    } else if let Some(arch) = host.arch.as_ref() {
        pairs.push((ux.arch_label, arch.clone()));
    }
    if let Some(uptime) = host.uptime_secs {
        pairs.push((ux.uptime_label, format_uptime(uptime, locale)));
    }
    if let Some(load) = host.load_avg {
        pairs.push((
            ux.load_label,
            format!("{:.2}  {:.2}  {:.2}", load[0], load[1], load[2]),
        ));
    }
    for (k, v) in pairs {
        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .text_size(metrics.caption_size())
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(k.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(v),
                ),
        );
    }
    card
}

fn monitor_cpu_card(
    cpu_percent: Option<f32>,
    ux: &copy::monitor_ux::MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let label = cpu_percent
        .map(|v| format!("{v:.1}%"))
        .unwrap_or_else(|| ux.cpu_warming.to_owned());
    let mut card = monitor_card(metrics).child(monitor_card_header(ux.cpu_label, label, metrics));
    if let Some(pct) = cpu_percent {
        card = card.child(monitor_progress_bar(
            pct,
            theme::swatch(palette::ACCENT),
            metrics,
        ));
    }
    card
}

fn monitor_memory_card(
    memory: Option<shellune_ssh::monitor::MemoryUsage>,
    swap: Option<shellune_ssh::monitor::SwapUsage>,
    ux: &copy::monitor_ux::MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let mem_value = memory
        .map(|m| format!("{:.1}%", m.usage_percent))
        .unwrap_or_else(|| ux.metric_unavailable.to_owned());
    let mut card =
        monitor_card(metrics).child(monitor_card_header(ux.memory_label, mem_value, metrics));
    if let Some(m) = memory {
        card = card
            .child(monitor_progress_bar(
                m.usage_percent,
                theme::swatch(palette::POSITIVE),
                metrics,
            ))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(format!(
                        "{} / {}",
                        format_bytes(m.used_bytes),
                        format_bytes(m.total_bytes)
                    )),
            );
    }
    if let Some(s) = swap {
        card = card
            .child(
                div()
                    .mt(metrics.scale(spacing::HAIRLINE))
                    .child(monitor_card_header(
                        ux.swap_label,
                        format!("{:.1}%", s.usage_percent),
                        metrics,
                    )),
            )
            .child(monitor_progress_bar(
                s.usage_percent,
                theme::swatch(palette::ACCENT),
                metrics,
            ))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(format!(
                        "{} / {}",
                        format_bytes(s.used_bytes),
                        format_bytes(s.total_bytes)
                    )),
            );
    }
    card
}

fn monitor_percent_trend_card(
    title: &str,
    current_label: String,
    series: Vec<Option<f32>>,
    color: gpui::Rgba,
    metrics: Metrics,
) -> Div {
    let normalized: Vec<Option<f32>> = series
        .into_iter()
        .map(|v| v.map(|p| (p / 100.0).clamp(0.0, 1.0)))
        .collect();
    monitor_card(metrics)
        .child(monitor_card_header(title, current_label, metrics))
        .child(monitor_sparkline(vec![(normalized, color)], metrics))
}

fn monitor_net_trend_card(
    title: &str,
    current_label: String,
    rx: Vec<Option<f64>>,
    tx: Vec<Option<f64>>,
    metrics: Metrics,
) -> Div {
    let max_rate = rx
        .iter()
        .chain(tx.iter())
        .filter_map(|v| *v)
        .filter(|v| v.is_finite() && *v > 0.0)
        .fold(1024.0_f64, f64::max);
    let rx_norm: Vec<Option<f32>> = rx
        .into_iter()
        .map(|v| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
        .collect();
    let tx_norm: Vec<Option<f32>> = tx
        .into_iter()
        .map(|v| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
        .collect();
    monitor_card(metrics)
        .child(monitor_card_header(title, current_label, metrics))
        .child(monitor_sparkline(
            vec![
                (rx_norm, theme::swatch(palette::ACCENT)),
                (tx_norm, theme::swatch(palette::POSITIVE)),
            ],
            metrics,
        ))
}

const MONITOR_SPARKLINE_HEIGHT: f32 = 64.0;
const MONITOR_SPARKLINE_GRID_STROKE: f32 = 1.0;
const MONITOR_SPARKLINE_LINE_STROKE: f32 = 1.75;
const MONITOR_SPARKLINE_DOT_STROKE: f32 = 2.5;
const MONITOR_SPARKLINE_DOT_HALF: f32 = 1.0;

/// Renders one or more `0.0..=1.0` trend series on a canvas, breaking polylines at `None` gaps.
fn monitor_sparkline(series: Vec<(Vec<Option<f32>>, gpui::Rgba)>, metrics: Metrics) -> Div {
    let grid_color = theme::faded(theme::swatch(palette::BORDER), 0.7);
    div()
        .w_full()
        .h(metrics.scale(MONITOR_SPARKLINE_HEIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if w <= 4.0 || h <= 4.0 {
                        return;
                    }
                    let pad = 4.0_f32;
                    let inner_w = (w - pad * 2.0).max(1.0);
                    let inner_h = (h - pad * 2.0).max(1.0);

                    // Subtle midpoint reference rule.
                    let mid_y = bounds.origin.y + px(pad + inner_h * 0.5);
                    let mut grid = PathBuilder::stroke(px(MONITOR_SPARKLINE_GRID_STROKE));
                    grid.move_to(point(bounds.origin.x + px(pad), mid_y));
                    grid.line_to(point(bounds.origin.x + px(w - pad), mid_y));
                    if let Ok(path) = grid.build() {
                        window.paint_path(path, grid_color);
                    }

                    for (points, color) in &series {
                        let count = points.len();
                        if count == 0 {
                            continue;
                        }
                        let step = if count > 1 {
                            inner_w / ((count - 1) as f32)
                        } else {
                            0.0
                        };
                        let mut segment: Vec<gpui::Point<Pixels>> = Vec::new();
                        let flush = |segment: &mut Vec<gpui::Point<Pixels>>,
                                     window: &mut Window| {
                            if segment.len() >= 2 {
                                let mut builder =
                                    PathBuilder::stroke(px(MONITOR_SPARKLINE_LINE_STROKE));
                                builder.move_to(segment[0]);
                                for pt in segment.iter().skip(1) {
                                    builder.line_to(*pt);
                                }
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, *color);
                                }
                            } else if segment.len() == 1 {
                                let pt = segment[0];
                                let mut builder =
                                    PathBuilder::stroke(px(MONITOR_SPARKLINE_DOT_STROKE));
                                builder.move_to(point(pt.x - px(MONITOR_SPARKLINE_DOT_HALF), pt.y));
                                builder.line_to(point(pt.x + px(MONITOR_SPARKLINE_DOT_HALF), pt.y));
                                if let Ok(path) = builder.build() {
                                    window.paint_path(path, *color);
                                }
                            }
                            segment.clear();
                        };

                        for (idx, value) in points.iter().enumerate() {
                            match value {
                                Some(norm) => {
                                    let x = bounds.origin.x + px(pad + (idx as f32) * step);
                                    let y = bounds.origin.y
                                        + px(pad + inner_h * (1.0 - norm.clamp(0.0, 1.0)));
                                    segment.push(point(x, y));
                                }
                                None => {
                                    // Explicit gap: break the polyline rather than drawing 0.
                                    flush(&mut segment, window);
                                }
                            }
                        }
                        flush(&mut segment, window);
                    }
                },
            )
            .size_full(),
        )
}
