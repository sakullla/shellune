//! GPUI rendering and async probe orchestration for the on-demand Monitor: the panel
//! beside a terminal and the same body in full screen (R1, R2, R3, R8).
//!
//! The panel watches either an SSH host (probes over the session's transport) or, for a
//! local terminal tab, the machine Shellune runs on ([`LocalMonitor`] and the local
//! Docker/Podman CLI). Both sources feed the same [`SessionMonitorState`].

use std::future::Future;
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_channel::oneshot;
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, BoxShadow, ClipboardItem, Context, DispatchPhase, Div, FontWeight,
    KeyDownEvent, MouseMoveEvent, PathBuilder, Pixels, SharedString, Stateful, Window, canvas, div,
    point, px,
};
use shellune_core::monitor::{
    ContainerLiveStats, ContainerMountSummary, ContainerRuntimeDetails, ExecError,
    MonitorModuleStatus, MonitorTimeWindow, NetworkPortEntry, POSIX_PROCESS_ACTIONS, ProcessAction,
    ProcessPlatform, ProcessTreeRow, ServiceAction, ServiceManagerKind, ServicePrivilege,
    ServiceState, SystemServiceEntry, TrendSeriesF32, TrendSeriesF64, compute_trend_stats_f32,
    compute_trend_stats_f64, is_sensitive_process, service_logs_args, service_logs_command,
};
use shellune_core::{SessionId, SessionKind, SessionState};
use shellune_ssh::Cancel;
use shellune_ssh::SharedSshTransport;
use shellune_ssh::monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerInfo, ContainerPrivilege,
    DEFAULT_MONITOR_TIMEOUT, DiskMountUsage, HostSystemInfo, MemoryUsage, MonitorError,
    NetInterfaceRate, ProcessEntry, ProcessSignal, container_logs_command, container_shell_command,
    probe_container_runtime_details, probe_containers, probe_ports, probe_processes,
    probe_resources_extended, probe_services, remove_container_image, run_container_action,
    run_service_action, send_process_signal,
};
use shellune_terminal::sysmon::{
    probe_local_container_runtime_details, probe_local_services, run_local_service_action,
};
use shellune_terminal::{LocalContainerCli, LocalMonitor, probe_local_containers};

use super::{DockTool, SessionSidePanel, ShelluneView};
use crate::app::components::{self, Variant};
use crate::app::copy::{
    self,
    monitor_ux::{
        ENGINE_DOCKER_SHORT, ENGINE_PODMAN_SHORT, MonitorUxStrings, PRIVILEGE_SUDO_SHORT, SORT_CPU,
        monitor_ux_for,
    },
    workbench_ux::workbench_ux_for,
};
use crate::app::icons::{self, Icon};
use crate::app::monitor::{
    ContainerSubTab, MAX_CONSECUTIVE_FAILURES, MAX_PROCESS_ROWS, MonitorChartKind, MonitorConfirm,
    MonitorDropdown, MonitorFailure, MonitorSourceKind, MonitorTab, ProcessFilterPreset,
    ProcessSortKey, ProcessViewMode, ServiceFilterState, SessionMonitorState, format_age,
    format_bytes, format_container_monitor_summary, format_host_monitor_summary, format_percent,
    format_port_monitor_summary, format_process_monitor_summary, format_rate, format_sample_clock,
    format_service_monitor_summary, format_socket_endpoint, format_uptime, ranked_disks,
    ranked_net_interfaces,
};
use crate::app::nav::Destination;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Metrics, Tone, palette, radius, spacing};

mod charts;
mod containers;
mod header;
mod menu;
mod ports;
mod processes;
mod resources;
mod runtime;
mod table;
mod telemetry;

pub(super) use menu::RowMenu;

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

/// Runs a blocking local collector call on the runtime's blocking pool (R2).
async fn run_blocking<T, F>(work: F) -> Result<T, MonitorError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, MonitorError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| {
            Err(MonitorError::CommandFailed {
                detail: format!("local sampler stopped: {error}"),
            })
        })
}

/// Resolves to `future`'s result, or to a cancellation once `cancel` fires; dropping the
/// local container future kills its child process (R2).
async fn cancellable<T, Fut>(future: Fut, cancel: Cancel) -> Result<T, MonitorError>
where
    Fut: Future<Output = Result<T, MonitorError>>,
{
    let mut future = std::pin::pin!(future);
    let cancelled = cancel.clone();
    let mut fired = std::pin::pin!(cancelled.cancelled());
    std::future::poll_fn(|cx| {
        if fired.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(MonitorError::Exec(ExecError::Cancelled)));
        }
        future.as_mut().poll(cx)
    })
    .await
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Refresh intervals offered by the toolbar dropdown, in seconds (R3).
pub(super) const MONITOR_INTERVAL_PRESETS: &[u16] = &[1, 2, 3, 5, 10, 15, 30, 60];

/// Unit scale constant for converting logical viewport width into scaled metrics units.
const MONITOR_SCALE_UNIT: f32 = 1.0;

/// Minimum logical workspace width to sample for the bottom bar's high-usage reading (R8).
const TELEMETRY_PILL_MIN_WIDTH: f32 = 620.0;

/// Background resource sampling keepalive window after Monitor -> Ask AI in narrow mode (10 min, R10).
const MONITOR_AI_KEEPALIVE_MS: u64 = 10 * 60 * 1_000;

/// Maximum containers whose mount summaries are inspected per refresh cycle (R9).
const MAX_CONTAINER_MOUNT_INSPECT: usize = 32;

/// Per-depth horizontal indentation for Process Tree rows (R9).
const TREE_INDENT_STEP: f32 = 12.0;

/// Height of individual per-core CPU bars among the CPU's details (R9).
const PER_CORE_BAR_HEIGHT: f32 = 4.0;

/// Width of the protocol column in the Ports tab (R9).
const PORT_PROTO_WIDTH: f32 = 40.0;

/// Width below which the process table drops its secondary columns, so that the process
/// name keeps room beside the fixed ones (R3).
const MONITOR_NARROW_WIDTH: f32 = 460.0;

const PROCESS_REGULAR_MIN_WIDTH: f32 = 500.0;
const CONTAINER_FILTER_FULL_LABEL_MIN_WIDTH: f32 = 650.0;
const CONFIRM_DETAILS_MAX_HEIGHT: f32 = 96.0;

/// Width from which the resource sections stand in two columns and the port, container and
/// service tables show their secondary columns (R8).
const MONITOR_TWO_COLUMN_WIDTH: f32 = 760.0;

/// Width from which the process table also shows the command line, state and run time (R8).
const MONITOR_WIDE_TABLE_WIDTH: f32 = 860.0;

/// CPU, memory, swap or disk usage at or above which a value is flagged as elevated.
const MONITOR_WARNING_USAGE_PERCENT: f32 = 75.0;

/// CPU, memory, swap or disk usage at or above which a value is flagged as high (R3).
const MONITOR_HIGH_USAGE_PERCENT: f32 = 90.0;

/// Mount usage from which a disk is called low on space, whichever mount is shown.
const MONITOR_LOW_DISK_PERCENT: f32 = 85.0;

/// Quick priming delay after the initial baseline sample so CPU% and network rates appear promptly.
#[cfg(not(test))]
const MONITOR_PRIMING_DELAY: Duration = Duration::from_millis(450);

/// The header's status dot, before zoom scaling (R3).
const STATUS_DOT_SIZE: f32 = 6.0;

/// Height of one first-load placeholder row, before zoom scaling (R3).
const PLACEHOLDER_ROW_HEIGHT: f32 = 28.0;

/// Fixed widths of the process table's columns, before zoom scaling (R3). Each holds its
/// heading with the sort arrow in both languages.
const COL_PID_WIDTH: f32 = 56.0;
const COL_PCT_WIDTH: f32 = 62.0;
/// A share in a wide table, where its bar has room.
const COL_SHARE_WIDTH: f32 = 88.0;
const COL_USER_WIDTH: f32 = 72.0;
const COL_RSS_WIDTH: f32 = 76.0;
const COL_ELAPSED_WIDTH: f32 = 88.0;

/// Most stops outside the monitor one Tab steps over.
const MAX_TAB_STEPS: usize = 256;

/// Spread of the ring around the control the keyboard is on.
const FOCUS_RING_SPREAD: f32 = 1.5;

/// How many of the process table's columns there is room for (R3, R8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessColumns {
    /// PID, name, CPU and memory.
    Narrow,
    /// Also the user and the resident size.
    Regular,
    /// Also the command line, the state and the run time.
    Wide,
}

impl ProcessColumns {
    /// The width of a share of the processor or the memory.
    const fn share_width(self) -> f32 {
        match self {
            Self::Narrow => COL_PCT_WIDTH,
            Self::Regular | Self::Wide => COL_SHARE_WIDTH,
        }
    }
}

/// Where one session's samples come from, with what reaching it needs (R2).
#[derive(Clone)]
enum MonitorSource {
    Ssh(SharedSshTransport),
    Local(Arc<LocalMonitor>),
}

/// The engine preference that names exactly `engine` (R2).
const fn exact_engine(engine: ContainerEngine) -> ContainerEnginePreference {
    match engine {
        ContainerEngine::Docker => ContainerEnginePreference::Docker,
        ContainerEngine::Podman => ContainerEnginePreference::Podman,
    }
}

/// The process actions a source offers, in display order (R2).
fn process_actions_for(kind: MonitorSourceKind) -> &'static [ProcessAction] {
    match kind {
        MonitorSourceKind::Ssh => &POSIX_PROCESS_ACTIONS,
        MonitorSourceKind::Local => ProcessPlatform::current().process_actions(),
    }
}

fn process_action_label(action: ProcessAction, ux: &MonitorUxStrings) -> String {
    match action {
        ProcessAction::Signal(signal) => signal.name().to_owned(),
        ProcessAction::Terminate => ux.end_process.to_owned(),
    }
}

fn service_action_label(action: ServiceAction, ux: &MonitorUxStrings) -> &'static str {
    match action {
        ServiceAction::Start => ux.action_start,
        ServiceAction::Stop => ux.action_stop,
        ServiceAction::Restart => ux.action_restart,
        ServiceAction::Reload => ux.action_reload,
    }
}

fn process_action_selector(action: ProcessAction) -> String {
    match action {
        ProcessAction::Signal(signal) => {
            format!("monitor.process.sig.{}", signal.name().to_ascii_lowercase())
        }
        ProcessAction::Terminate => "monitor.process.end".to_owned(),
    }
}

impl ShelluneView {
    /// Where session `id` would be monitored from: its SSH host, this machine for a local
    /// terminal tab, or nothing for serial, Telnet, RDP and VNC (R1, R2).
    pub(super) fn monitor_source_kind(&self, id: SessionId) -> Option<MonitorSourceKind> {
        match self.workspace.session(id)?.kind() {
            SessionKind::Remote { .. } => Some(MonitorSourceKind::Ssh),
            SessionKind::Local { .. } if self.pane_for(id).is_some() => {
                Some(MonitorSourceKind::Local)
            }
            _ => None,
        }
    }

    /// Whether monitoring is available for session `id`: an SSH or local terminal tab
    /// with at least one monitor module enabled (R1, R2).
    pub(super) fn monitor_available_for(&self, id: SessionId) -> bool {
        self.monitor_prefs.any_enabled() && self.monitor_source_kind(id).is_some()
    }

    /// Whether monitoring is available for the currently active session.
    pub(super) fn monitor_available_for_active(&self) -> bool {
        self.active.is_some_and(|id| self.monitor_available_for(id))
    }

    /// Whether the monitor side panel is currently open and drawn beside a terminal (R3: allows coexistence with SFTP/AI).
    pub(super) fn monitor_side_panel_drawn(&self) -> bool {
        self.monitor_available_for_active()
            && self.right_dock_tool_drawn(crate::app::workbench::DockTool::Monitor)
    }

    /// Whether the full-screen monitor is on screen for the session it was opened for,
    /// with no tool over it (R8).
    pub(super) fn monitor_fullscreen_drawn(&self) -> bool {
        self.workspace.destination() == Destination::Monitor
            && self.monitor.fullscreen_session.is_some()
            && self.monitor.fullscreen_session == self.active
            && self.monitor_available_for_active()
            && self.tool.is_none()
    }

    /// Whether the monitor is on screen, beside the terminal or in full screen.
    pub(super) fn monitor_drawn(&self) -> bool {
        self.monitor_side_panel_drawn() || self.monitor_fullscreen_drawn()
    }

    /// Whether the active session can show its monitor in full screen (R8).
    pub(super) fn monitor_can_fill_window(&self) -> bool {
        self.monitor_available_for_active() && self.can_dock_to_side_panel()
    }

    /// Whether the terminal workspace is wide enough for the bottom bar's high-usage
    /// reading; a narrower one is not sampled for it (R8).
    pub(super) fn monitor_telemetry_pill_fits(&self) -> bool {
        let available_w = f32::from(self.viewport_width - self.workbench_left_inline_width());
        let scale = f32::from(self.metrics().scale(MONITOR_SCALE_UNIT)).max(0.5);
        (available_w / scale) >= TELEMETRY_PILL_MIN_WIDTH
    }

    /// Whether the current terminal session is sampled for the bottom bar (R8).
    ///
    /// Only for SSH and local terminal tabs when Monitor is closed, the setting is on,
    /// the workspace is wide enough, and no blocking tool modal / focus mode / fullscreen
    /// remote desktop is active. This decides the sampling alone: the bar stays silent
    /// until a sample is high ([`Self::monitor_high_readings`]), and goes on being
    /// sampled meanwhile (R2).
    pub(super) fn monitor_telemetry_pill_active(&self) -> bool {
        if self.focus_mode
            || self.desktop_fullscreen.is_some()
            || self.tool.is_some()
            || self.monitor_drawn()
            || !self.shows_terminal(self.workspace.destination())
            || !self.monitor_prefs.is_enabled()
            || !self.monitor_prefs.resources_enabled()
            || !self.monitor_prefs.status_pill_enabled()
            || !self.monitor_telemetry_pill_fits()
        {
            return false;
        }
        self.bar_session().is_some_and(|id| {
            self.monitor_source_kind(id).is_some()
                && self
                    .workspace
                    .session(id)
                    .is_some_and(|s| matches!(s.state(), SessionState::Connected))
        })
    }

    /// Whether narrow-mode Monitor -> Ask AI background sampling keepalive is active (R10).
    pub(super) fn monitor_background_keepalive_active(&self) -> bool {
        if self.focus_mode
            || self.desktop_fullscreen.is_some()
            || self.tool.is_some()
            || !self.shows_terminal(self.workspace.destination())
            || !self.monitor_prefs.is_enabled()
            || !self.monitor_prefs.resources_enabled()
        {
            return false;
        }
        let Some(id) = self.active else {
            return false;
        };
        if self.monitor_source_kind(id).is_none() {
            return false;
        }
        let now = now_unix_ms();
        self.monitor.get(id).is_some_and(|st| {
            st.should_poll()
                && st
                    .background_keepalive_until_ms
                    .is_some_and(|until| now < until)
        })
    }

    /// Whether the monitor may poll right now: window in front, monitoring enabled, and
    /// either the Monitor surface is drawn, the bottom-bar telemetry pill is active, or
    /// AI background keepalive is running (R2, R8, R10).
    fn monitor_may_poll(&self) -> bool {
        !self.monitor.window_inactive
            && self.monitor_prefs.any_enabled()
            && (self.monitor_drawn()
                || self.monitor_telemetry_pill_active()
                || self.monitor_background_keepalive_active())
    }

    /// The full-screen page is being shown for the active session (R8).
    pub(super) fn monitor_enter_fullscreen(&mut self, cx: &mut Context<Self>) {
        self.monitor_prepare_fields(cx);
        if let Some(id) = self.active {
            self.monitor.enter_fullscreen(id);
        }
    }

    /// After the monitor moved between the side and the full screen, or was covered or
    /// uncovered. A move alone leaves the running timer and the probe in flight as they
    /// are, so it neither samples again nor drops a sample; anything else starts or
    /// stops the sampling (R8).
    pub(super) fn monitor_follow_surface(&mut self, cx: &mut Context<Self>) {
        if !self.monitor_polls_active() {
            self.monitor_sync_polling(true, cx);
        }
    }

    /// Whether the active session is already being sampled on a timer.
    fn monitor_polls_active(&self) -> bool {
        self.monitor_may_poll()
            && self.active.is_some()
            && self.monitor.poll_timer_session == self.active
    }

    /// Leaves a full-screen page whose session was closed, replaced or can no longer be
    /// monitored, and carries the page's scrolling back once it is gone (R8).
    pub(super) fn monitor_settle_fullscreen(&mut self, cx: &mut Context<Self>) {
        if self.workspace.destination() == Destination::Monitor
            && !(self.monitor.fullscreen_session == self.active
                && self.monitor_available_for_active())
        {
            self.workspace.select(Destination::LocalShells);
            self.workspace
                .set_context(shellune_core::PanelSection::None);
            self.restore_focus_pending = true;
            self.pane_focus_pending = self.active;
            cx.notify();
        }
        if self.workspace.destination() != Destination::Monitor {
            self.monitor.leave_fullscreen();
        }
    }

    /// What the monitor's shortcut and palette entry do: close the full screen back to
    /// the terminal as the AI's does, or open and close the panel beside it. Returns
    /// whether there was a monitor to act on.
    pub(super) fn toggle_monitor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.workspace.destination() == Destination::Monitor {
            self.select(Destination::LocalShells, window, cx);
            return true;
        }
        if !self.monitor_available_for_active() || !self.side_panel_context() {
            return false;
        }
        self.toggle_side_panel_tab(SessionSidePanel::Monitor, cx);
        true
    }

    /// Escape inside the monitor: an open question, then an open dropdown (R8).
    pub(super) fn monitor_handle_escape_layer(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.active.and_then(|id| self.monitor.get_mut(id)) else {
            return false;
        };
        let closed = state.pending_confirm.take().is_some() || state.open_dropdown.take().is_some();
        if closed {
            cx.notify();
        }
        closed
    }

    /// Whether `id` can be probed right now: a connected SSH session with a live
    /// transport, or a running local terminal (R1, R2).
    fn monitor_session_connected(&self, id: SessionId, cx: &gpui::App) -> bool {
        let Some(session) = self.workspace.session(id) else {
            return false;
        };
        if !matches!(session.state(), SessionState::Connected) {
            return false;
        }
        #[cfg(test)]
        if self.monitor_ssh_connected_in_test {
            return true;
        }
        match self.monitor_source_kind(id) {
            Some(MonitorSourceKind::Ssh) => self
                .pane_for(id)
                .and_then(|pane| pane.read(cx).shared_ssh_transport())
                .is_some(),
            Some(MonitorSourceKind::Local) => true,
            None => false,
        }
    }

    fn monitor_source(&mut self, id: SessionId, cx: &gpui::App) -> Option<MonitorSource> {
        match self.monitor_source_kind(id)? {
            MonitorSourceKind::Ssh => self
                .pane_for(id)
                .and_then(|pane| pane.read(cx).shared_ssh_transport())
                .map(MonitorSource::Ssh),
            MonitorSourceKind::Local => {
                if !self.monitor_session_connected(id, cx) {
                    return None;
                }
                Some(MonitorSource::Local(self.monitor.local_monitor()))
            }
        }
    }

    /// Opens the monitor side panel for the active SSH or local terminal session.
    pub(super) fn open_monitor_panel(&mut self, cx: &mut Context<Self>) {
        if !self.monitor_available_for_active() {
            return;
        }
        self.show_side_panel_tab(SessionSidePanel::Monitor, cx);
    }

    /// Prepares monitor UI fields and triggers an initial probe + polling loop when active.
    pub(super) fn monitor_prepare_for_display(&mut self, cx: &mut Context<Self>) {
        self.monitor_prepare_fields(cx);
        self.monitor_sync_polling(true, cx);
    }

    /// The session's state and its filter fields, without touching the sampling.
    pub(super) fn monitor_prepare_fields(&mut self, cx: &mut Context<Self>) {
        self.ensure_monitor_filter_fields(cx);
        if let Some(session_id) = self.active
            && self.monitor_source_kind(session_id).is_some()
        {
            self.monitor.ensure(session_id, &self.monitor_prefs);
        }
        self.monitor_sync_filter_fields(cx);
    }

    /// Synchronizes the window-scoped Monitor filter TextFields with `self.active` (R2, R9).
    pub(super) fn monitor_sync_filter_fields(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active else {
            return;
        };
        if self.monitor_source_kind(session_id).is_none() {
            return;
        }
        let (proc_filter, ports_filter, ctr_filter, svc_filter) = self
            .monitor
            .get(session_id)
            .map(|state| {
                (
                    state.process_filter.clone(),
                    state.port_list.query().to_owned(),
                    state.container_filter.clone(),
                    state.services_filter.clone(),
                )
            })
            .unwrap_or_default();
        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                if field.text() != proc_filter {
                    field.set_text(proc_filter, cx);
                }
            });
        }
        if let Some(field) = self.monitor_ports_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                if field.text() != ports_filter {
                    field.set_text(ports_filter, cx);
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
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                if field.text() != svc_filter {
                    field.set_text(svc_filter, cx);
                }
            });
        }
    }

    /// Updates Monitor filter fields and polling whenever the active session changes (R1, R2).
    pub(super) fn monitor_on_active_session_changed(&mut self, cx: &mut Context<Self>) {
        self.monitor_settle_fullscreen(cx);
        if self
            .right_dock
            .contains(crate::app::workbench::DockTool::Monitor)
        {
            self.monitor_sync_filter_fields(cx);
        }
        self.monitor_follow_surface(cx);
    }

    /// The window came to the front or went to the background: polling stops in the
    /// background and resumes, with an immediate sample, on return (R2).
    pub(super) fn monitor_on_window_activation(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.monitor.window_inactive == !active {
            return;
        }
        self.monitor.window_inactive = !active;
        if active {
            self.monitor_sync_polling(true, cx);
        } else {
            self.monitor.stop_all_polling();
        }
        cx.notify();
    }

    /// Safety net called during render so polling always tracks Monitor visibility even when
    /// an external overlay (e.g. Notes, AI, Snippets, or MCP) closes `self.tool`.
    pub(super) fn monitor_reconcile_on_render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_may_poll() {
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
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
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
        if self.monitor_ports_filter_field.is_none() {
            let field = cx.new(|cx| {
                let mut field = TextField::new(wb.monitor_ports_filter_placeholder, cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            });
            cx.observe(&field, |view, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(id) = view.active
                    && let Some(state) = view.monitor.get_mut(id)
                    && state.port_list.query() != text
                {
                    state.set_port_filter(text, state.port_list.scope());
                    cx.notify();
                }
            })
            .detach();
            self.monitor_ports_filter_field = Some(field);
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
                    state.container_actions_for = None;
                    cx.notify();
                }
            })
            .detach();
            self.monitor_container_filter_field = Some(field);
        }
        if self.monitor_services_filter_field.is_none() {
            let field = cx.new(|cx| {
                let mut field = TextField::new(wb.monitor_services_filter_placeholder, cx);
                field.set_leading_icon(Icon::Search, cx);
                field.set_clearable(true, cx);
                field
            });
            cx.observe(&field, |view, field, cx| {
                let text = field.read(cx).text().to_owned();
                if let Some(id) = view.active
                    && let Some(state) = view.monitor.get_mut(id)
                    && state.services_filter != text
                {
                    state.services_filter = text;
                    cx.notify();
                }
            })
            .detach();
            self.monitor_services_filter_field = Some(field);
        }
    }

    /// Synchronizes monitor polling with panel visibility, active session, sub-tab,
    /// window activation and preferences.
    ///
    /// Guarantees zero probes when disabled, collapsed, on a session that cannot be
    /// monitored, in the background, paused, disconnected, or stopped after failures.
    pub(super) fn monitor_sync_polling(&mut self, immediate: bool, cx: &mut Context<Self>) {
        if !self.monitor_may_poll() {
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
                if !view.monitor_may_poll() || view.active != Some(session_id) {
                    view.monitor.stop_all_polling();
                    return;
                }
                if !view.monitor_session_connected(session_id, cx) {
                    view.monitor.poll_timer_session = None;
                    if let Some(state) = view.monitor.get_mut(session_id) {
                        state.cancel_in_flight();
                    }
                    cx.notify();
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
        if !self.monitor_may_poll() || self.active != Some(session_id) || self.monitor.frozen {
            return;
        }
        let Some(source) = self.monitor_source(session_id, cx) else {
            return;
        };
        let background_resources = !self.monitor_drawn();
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        // Serialize probes per session so background telemetry pill & panel never launch duplicate SSH probes (R8).
        if state.in_flight {
            return;
        }
        let tab = if background_resources {
            MonitorTab::Resources
        } else {
            state.active_tab
        };
        if !self.monitor_prefs.is_tab_enabled(tab) {
            return;
        }
        let engine_pref = state.engine_pref;
        let privilege = state.privilege;
        let (generation, cancel) = state.begin_probe();
        #[cfg(test)]
        {
            self.monitor.probe_dispatch_count = self.monitor.probe_dispatch_count.saturating_add(1);
            // GPUI tests seed local samples directly: sampling the real machine from a
            // test would race the assertions on its rows.
            if matches!(source, MonitorSource::Local(_)) {
                if let Some(state) = self.monitor.get_mut(session_id) {
                    state.in_flight = false;
                    state.cancel = None;
                }
                return;
            }
        }
        cx.notify();

        match (tab, source) {
            (MonitorTab::Resources, MonitorSource::Ssh(transport)) => {
                let rx = spawn_monitor_op(async move {
                    probe_resources_extended(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel))
                        .await
                });
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    background_resources,
                    rx,
                    SessionMonitorState::apply_extended_resource_sample,
                    cx,
                );
            }
            (MonitorTab::Resources, MonitorSource::Local(local)) => {
                let rx = spawn_monitor_op(cancellable(
                    run_blocking(move || local.sample_resources_extended()),
                    cancel,
                ));
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    background_resources,
                    rx,
                    SessionMonitorState::apply_extended_resource_snapshot,
                    cx,
                );
            }
            (MonitorTab::Processes, MonitorSource::Ssh(transport)) => {
                let rx = spawn_monitor_op(async move {
                    probe_processes(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel)).await
                });
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_processes,
                    cx,
                );
            }
            (MonitorTab::Processes, MonitorSource::Local(local)) => {
                let rx = spawn_monitor_op(cancellable(
                    run_blocking(move || local.sample_processes()),
                    cancel,
                ));
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_processes,
                    cx,
                );
            }
            (MonitorTab::Ports, MonitorSource::Ssh(transport)) => {
                let rx = spawn_monitor_op(async move {
                    probe_ports(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel)).await
                });
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_ports,
                    cx,
                );
            }
            (MonitorTab::Ports, MonitorSource::Local(local)) => {
                let rx = spawn_monitor_op(cancellable(
                    async move { Ok(local.probe_ports(DEFAULT_MONITOR_TIMEOUT).await) },
                    cancel,
                ));
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_ports,
                    cx,
                );
            }
            (MonitorTab::Containers, MonitorSource::Ssh(transport)) => {
                let rx = spawn_monitor_op(async move {
                    let overview = probe_containers(
                        &transport,
                        engine_pref,
                        privilege,
                        DEFAULT_MONITOR_TIMEOUT,
                        Some(&cancel),
                    )
                    .await?;
                    let ids: Vec<String> = overview
                        .containers
                        .iter()
                        .take(MAX_CONTAINER_MOUNT_INSPECT)
                        .map(|c| c.id.clone())
                        .collect();
                    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
                    let runtime = if id_refs.is_empty() {
                        ContainerRuntimeDetails::default()
                    } else {
                        match probe_container_runtime_details(
                            &transport,
                            overview.engine,
                            overview.privilege,
                            &id_refs,
                            DEFAULT_MONITOR_TIMEOUT,
                            Some(&cancel),
                        )
                        .await
                        {
                            Ok(details) => details,
                            Err(MonitorError::Exec(
                                err @ (ExecError::Cancelled | ExecError::ConnectionLost(_)),
                            )) => return Err(MonitorError::Exec(err)),
                            Err(err) => ContainerRuntimeDetails {
                                stats: MonitorModuleStatus::from_monitor_error(&err),
                                mounts: MonitorModuleStatus::from_monitor_error(&err),
                            },
                        }
                    };
                    Ok((overview, runtime))
                });
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_containers_with_runtime,
                    cx,
                );
            }
            (MonitorTab::Containers, MonitorSource::Local(_)) => {
                let rx = spawn_monitor_op(cancellable(
                    async move {
                        let overview =
                            probe_local_containers(engine_pref, DEFAULT_MONITOR_TIMEOUT).await?;
                        let ids: Vec<String> = overview
                            .containers
                            .iter()
                            .take(MAX_CONTAINER_MOUNT_INSPECT)
                            .map(|c| c.id.clone())
                            .collect();
                        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
                        let runtime = if id_refs.is_empty() {
                            ContainerRuntimeDetails::default()
                        } else {
                            probe_local_container_runtime_details(
                                exact_engine(overview.engine),
                                &id_refs,
                                DEFAULT_MONITOR_TIMEOUT,
                            )
                            .await
                        };
                        Ok((overview, runtime))
                    },
                    cancel,
                ));
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_containers_with_runtime,
                    cx,
                );
            }
            (MonitorTab::Services, MonitorSource::Ssh(transport)) => {
                let rx = spawn_monitor_op(async move {
                    probe_services(&transport, DEFAULT_MONITOR_TIMEOUT, Some(&cancel)).await
                });
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_services,
                    cx,
                );
            }
            (MonitorTab::Services, MonitorSource::Local(_)) => {
                let rx = spawn_monitor_op(cancellable(
                    async move { Ok(probe_local_services(DEFAULT_MONITOR_TIMEOUT).await) },
                    cancel,
                ));
                self.monitor_await_probe(
                    session_id,
                    generation,
                    tab,
                    false,
                    rx,
                    SessionMonitorState::apply_services,
                    cx,
                );
            }
        }
    }

    /// Waits for one probe and applies its outcome, unless the session moved on (a newer
    /// probe, another sub-tab) in the meantime (R2, R8).
    #[allow(clippy::too_many_arguments)]
    fn monitor_await_probe<T: Send + 'static>(
        &mut self,
        session_id: SessionId,
        generation: u64,
        tab: MonitorTab,
        background_resources: bool,
        rx: oneshot::Receiver<Result<T, MonitorError>>,
        apply: fn(&mut SessionMonitorState, T),
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let Some(state) = view.monitor.get_mut(session_id) else {
                    return;
                };
                if state.generation != generation
                    || (!background_resources && state.active_tab != tab)
                {
                    return;
                }
                match outcome {
                    Ok(Ok(value)) => apply(state, value),
                    Ok(Err(MonitorError::Exec(ExecError::Cancelled))) => {
                        state.in_flight = false;
                        state.cancel = None;
                    }
                    Ok(Err(error)) => {
                        state.apply_failure_for_tab(
                            tab,
                            MonitorFailure::from_error(&error),
                            now_unix_ms(),
                        );
                    }
                    Err(_) => {
                        state.apply_failure_for_tab(
                            tab,
                            MonitorFailure::Transient("probe channel closed".to_owned()),
                            now_unix_ms(),
                        );
                    }
                }
                let prime_gen = state.generation;
                let needs_priming = tab == MonitorTab::Resources
                    && state.should_poll()
                    && !state.in_flight
                    && state.sampler.history().len() == 1
                    && state
                        .latest_resource
                        .as_ref()
                        .is_some_and(|snap| snap.cpu_percent.is_none());
                let stopped = !state.should_poll();
                if stopped && view.monitor.poll_timer_session == Some(session_id) {
                    view.monitor.poll_timer_generation =
                        view.monitor.poll_timer_generation.wrapping_add(1);
                    view.monitor.poll_timer_session = None;
                }
                #[cfg(not(test))]
                if needs_priming && view.monitor_prefs.interval_secs() > 1 {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(MONITOR_PRIMING_DELAY).await;
                        let _ = this.update(cx, |view, cx| {
                            let ready = view.monitor_may_poll()
                                && view.active == Some(session_id)
                                && view.monitor.get(session_id).is_some_and(|st| {
                                    st.generation == prime_gen
                                        && (st.active_tab == MonitorTab::Resources
                                            || !view.monitor_drawn())
                                        && st.should_poll()
                                        && !st.in_flight
                                });
                            if ready {
                                view.monitor_dispatch_probe(session_id, cx);
                            }
                        });
                    })
                    .detach();
                }
                #[cfg(test)]
                let _ = (needs_priming, prime_gen);
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Preference setters (R1, R2)
    // -----------------------------------------------------------------------

    /// Enables or disables the monitoring master switch (R1, R2).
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

    /// Enables or disables the Ports sub-module (R9).
    pub(super) fn set_monitor_ports_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.ports_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Enables or disables the Containers sub-module (R2).
    pub(super) fn set_monitor_containers_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.containers_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Enables or disables the Services sub-module (R9).
    pub(super) fn set_monitor_services_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.monitor_prefs.services_enabled = Some(enabled);
        self.reconcile_monitor_after_pref_change(cx);
    }

    /// Updates the monitor polling interval in seconds (`1..=60`, R1).
    pub(super) fn set_monitor_interval_secs(&mut self, secs: u16, cx: &mut Context<Self>) {
        self.monitor_prefs.set_interval_secs(secs);
        self.monitor_sync_polling(false, cx);
        cx.notify();
    }

    /// Toggles the bottom-bar live telemetry status pill (R8).
    pub(super) fn set_monitor_status_pill_enabled(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.monitor_prefs.status_pill = Some(enabled);
        self.monitor_status_pill_pref = Some(enabled);
        self.persist_preferences();
        self.monitor_sync_polling(enabled, cx);
        cx.notify();
    }

    pub(super) fn reconcile_monitor_after_pref_change(&mut self, cx: &mut Context<Self>) {
        self.monitor.reconcile_all(&self.monitor_prefs);
        if self.monitor_prefs.any_enabled() {
            self.monitor_sync_polling(true, cx);
        } else {
            if self
                .right_dock
                .close(crate::app::workbench::DockTool::Monitor)
                || self.session_side_panel == Some(SessionSidePanel::Monitor)
            {
                self.sync_session_side_panel_from_dock();
                if self.right_dock.is_empty() {
                    self.pane_focus_pending = self.active;
                }
            }
            self.monitor_settle_fullscreen(cx);
            self.monitor.stop_all_polling();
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
        state.open_dropdown = None;
        self.monitor_sync_polling(true, cx);
        cx.notify();
    }

    fn monitor_toggle_dropdown(
        &mut self,
        session_id: SessionId,
        dropdown: MonitorDropdown,
        cx: &mut Context<Self>,
    ) {
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.open_dropdown = if state.open_dropdown == Some(dropdown) {
            None
        } else {
            Some(dropdown)
        };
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
        if !self.monitor_drawn() || !self.monitor_session_connected(session_id, cx) {
            return;
        }
        let should_poll = {
            let state = self.monitor.ensure(session_id, &self.monitor_prefs);
            state.retry();
            state.should_poll()
        };
        self.monitor_dispatch_probe(session_id, cx);
        if should_poll && !self.monitor.window_inactive {
            self.monitor_schedule_next_tick(session_id, cx);
        }
        cx.notify();
    }

    /// Asks for `action` on process `pid`: `KILL`, End process, and anything aimed at
    /// Shellune itself or a system-critical process wait for a confirmation naming the
    /// PID and name; the rest run at once (R2).
    fn monitor_request_process_action(
        &mut self,
        session_id: SessionId,
        process: &ProcessEntry,
        action: ProcessAction,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_session_connected(session_id, cx) {
            return;
        }
        let Some(kind) = self.monitor_source_kind(session_id) else {
            return;
        };
        if !process_actions_for(kind).contains(&action) {
            return;
        }
        let sensitive = match kind {
            MonitorSourceKind::Local => {
                LocalMonitor::is_sensitive_process(process.pid, &process.command)
            }
            // A remote host's PID never matches Shellune's own process.
            MonitorSourceKind::Ssh => is_sensitive_process(process.pid, &process.command, 0),
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        if state.process_action_busy {
            return;
        }
        state.open_dropdown = None;
        if !state.process_target_current(process) {
            let ux = monitor_ux_for(self.workspace.locale());
            state.process_notice = Some((Tone::Warning, ux.target_changed.to_owned()));
            cx.notify();
            return;
        }
        if action.requires_confirmation() || sensitive {
            state.confirm_process(process, action, sensitive);
            cx.notify();
            return;
        }
        self.monitor_execute_process_action(session_id, process.pid, action, cx);
    }

    fn monitor_execute_process_action(
        &mut self,
        session_id: SessionId,
        pid: u32,
        action: ProcessAction,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.monitor_source(session_id, cx) else {
            return;
        };
        let rx = match (source, action) {
            (MonitorSource::Ssh(transport), ProcessAction::Signal(signal)) => {
                spawn_monitor_op(async move {
                    send_process_signal(&transport, pid, signal, DEFAULT_MONITOR_TIMEOUT, None)
                        .await
                })
            }
            (MonitorSource::Ssh(_), ProcessAction::Terminate) => return,
            (MonitorSource::Local(local), action) => {
                spawn_monitor_op(run_blocking(move || local.send_process_action(pid, action)))
            }
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.process_action_busy = true;
        state.process_notice = None;
        let connection = state.connection_generation;
        #[cfg(test)]
        {
            self.monitor.process_action_count = self.monitor.process_action_count.saturating_add(1);
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                let Some(state) = view.monitor.action_state(session_id, connection) else {
                    return;
                };
                state.process_action_busy = false;
                let pid_text = pid.to_string();
                match outcome {
                    Ok(Ok(())) => {
                        let message = match action {
                            ProcessAction::Signal(signal) => copy::fill(
                                ux.signal_sent,
                                &[("signal", signal.name()), ("pid", &pid_text)],
                            ),
                            ProcessAction::Terminate => {
                                copy::fill(ux.process_ended, &[("pid", &pid_text)])
                            }
                        };
                        state.process_notice = Some((Tone::Positive, message));
                        if state.active_tab == MonitorTab::Processes {
                            view.monitor_dispatch_probe(session_id, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        state.process_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.signal_failed,
                                &[("pid", &pid_text), ("reason", &error.to_string())],
                            ),
                        ));
                    }
                    Err(_) => {
                        state.process_notice = Some((
                            Tone::Danger,
                            copy::fill(
                                ux.signal_failed,
                                &[("pid", &pid_text), ("reason", "channel closed")],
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
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        if state.container_action_busy || state.sample_predates_connection(MonitorTab::Containers) {
            return;
        }
        if action.requires_confirmation() {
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

    /// Asks before removing an image: the row's button and its menu both come here (R2).
    fn monitor_request_image_remove(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        id: String,
        reference: String,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_session_connected(session_id, cx) {
            return;
        }
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        if state.container_action_busy || state.sample_predates_connection(MonitorTab::Containers) {
            return;
        }
        state.pending_confirm = Some(MonitorConfirm::ImageRemove {
            engine,
            privilege,
            id,
            reference,
        });
        cx.notify();
    }

    /// Runs one container command against the session's engine: over SSH with the
    /// chosen privilege, or the local CLI as the current user (R2).
    fn monitor_spawn_container_op(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        op: ContainerOp,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<Result<(), MonitorError>>> {
        match self.monitor_source(session_id, cx)? {
            MonitorSource::Ssh(transport) => Some(spawn_monitor_op(async move {
                match op {
                    ContainerOp::Action(action, id) => {
                        run_container_action(
                            &transport,
                            engine,
                            privilege,
                            action,
                            &id,
                            DEFAULT_MONITOR_TIMEOUT,
                            None,
                        )
                        .await
                    }
                    ContainerOp::RemoveImage(id) => {
                        remove_container_image(
                            &transport,
                            engine,
                            privilege,
                            &id,
                            DEFAULT_MONITOR_TIMEOUT,
                            None,
                        )
                        .await
                    }
                }
            })),
            MonitorSource::Local(_) => Some(spawn_monitor_op(async move {
                let cli = LocalContainerCli::detect(exact_engine(engine))?;
                match op {
                    ContainerOp::Action(action, id) => {
                        cli.run_action(action, &id, DEFAULT_MONITOR_TIMEOUT).await
                    }
                    ContainerOp::RemoveImage(id) => {
                        cli.remove_image(&id, DEFAULT_MONITOR_TIMEOUT).await
                    }
                }
            })),
        }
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
        let Some(rx) = self.monitor_spawn_container_op(
            session_id,
            engine,
            privilege,
            ContainerOp::Action(action, id.clone()),
            cx,
        ) else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.container_action_busy = true;
        state.container_notice = None;
        let connection = state.connection_generation;
        cx.notify();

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
                let target = if name.is_empty() { id } else { name };
                view.monitor_finish_container_op(
                    session_id,
                    connection,
                    action_label,
                    &target,
                    outcome,
                    cx,
                );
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
        let Some(rx) = self.monitor_spawn_container_op(
            session_id,
            engine,
            privilege,
            ContainerOp::RemoveImage(id),
            cx,
        ) else {
            return;
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.container_action_busy = true;
        state.container_notice = None;
        let connection = state.connection_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                view.monitor_finish_container_op(
                    session_id,
                    connection,
                    ux.action_remove,
                    &reference,
                    outcome,
                    cx,
                );
            });
        })
        .detach();
    }

    fn monitor_finish_container_op(
        &mut self,
        session_id: SessionId,
        connection: u64,
        action_label: &str,
        target: &str,
        outcome: Result<Result<(), MonitorError>, oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        let ux = monitor_ux_for(self.workspace.locale());
        let Some(state) = self.monitor.action_state(session_id, connection) else {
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
                if state.active_tab == MonitorTab::Containers {
                    self.monitor_dispatch_probe(session_id, cx);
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
    }

    /// Container logs or a shell: typed into the SSH terminal, or run in a new local
    /// terminal tab for this machine (R2).
    #[allow(clippy::too_many_arguments)]
    fn monitor_open_container_command(
        &mut self,
        session_id: SessionId,
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        container_id: &str,
        container_name: &str,
        logs: bool,
        cx: &mut Context<Self>,
    ) {
        match self.monitor_source_kind(session_id) {
            Some(MonitorSourceKind::Ssh) => {
                let command = if logs {
                    container_logs_command(engine, privilege, container_id, 200, true)
                } else {
                    container_shell_command(engine, privilege, container_id, None)
                };
                if let Ok(command) = command {
                    self.monitor_send_terminal_command(session_id, command, cx);
                }
            }
            Some(MonitorSourceKind::Local) => {
                let built = LocalContainerCli::detect(exact_engine(engine)).and_then(|cli| {
                    if logs {
                        cli.logs_command(container_id, 200, true)
                    } else {
                        cli.shell_command(container_id, None)
                    }
                });
                let ux = monitor_ux_for(self.workspace.locale());
                match built {
                    Ok(command) => {
                        let verb = if logs {
                            ux.action_logs
                        } else {
                            ux.action_shell
                        };
                        let title = format!("{verb} · {container_name}");
                        let shell = shellune_core::LocalShell::new(
                            title,
                            command.program.to_string_lossy().into_owned(),
                        )
                        .with_args(command.args);
                        if let Some(state) = self.monitor.get_mut(session_id) {
                            state.container_notice =
                                Some((Tone::Positive, ux.opened_in_new_tab.to_owned()));
                        }
                        #[cfg(test)]
                        {
                            self.monitor.local_launches.push(shell);
                            cx.notify();
                        }
                        #[cfg(not(test))]
                        self.start_shell(shell, cx);
                    }
                    Err(error) => {
                        if let Some(state) = self.monitor.get_mut(session_id) {
                            state.container_notice = Some((Tone::Danger, error.to_string()));
                        }
                        cx.notify();
                    }
                }
            }
            None => {}
        }
    }

    /// Leaves full-screen Monitor back to the terminal workspace while docking Monitor
    /// beside the terminal when the viewport allows (R8, R10).
    pub(super) fn monitor_exit_fullscreen_to_terminal(&mut self, cx: &mut Context<Self>) {
        if self.workspace.destination() != Destination::Monitor {
            return;
        }
        if self.side_panel_dock_capable() {
            self.right_dock
                .open(crate::app::workbench::DockTool::Monitor);
        } else {
            self.right_dock
                .close(crate::app::workbench::DockTool::Monitor);
        }
        self.sync_session_side_panel_from_dock();
        self.workspace.select(Destination::LocalShells);
        self.workspace
            .set_context(shellune_core::PanelSection::None);
        self.monitor_settle_fullscreen(cx);
        self.monitor_follow_surface(cx);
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
            self.monitor_exit_fullscreen_to_terminal(cx);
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
        let Some(state) = self.monitor.get_mut(session_id) else {
            return;
        };
        let Some(confirm) = state.pending_confirm.take() else {
            return;
        };
        if !state.confirm_target_current(&confirm) {
            let ux = monitor_ux_for(self.workspace.locale());
            let notice = Some((Tone::Warning, ux.target_changed.to_owned()));
            match confirm {
                MonitorConfirm::Process { .. } => state.process_notice = notice,
                MonitorConfirm::ServiceAction { .. } => state.service_notice = notice,
                MonitorConfirm::ContainerAction { .. } | MonitorConfirm::ImageRemove { .. } => {
                    state.container_notice = notice;
                }
            }
            cx.notify();
            return;
        }
        match confirm {
            MonitorConfirm::Process { pid, action, .. } => {
                self.monitor_execute_process_action(session_id, pid, action, cx);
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
            MonitorConfirm::ServiceAction {
                manager,
                privilege,
                action,
                name,
            } => {
                self.monitor_execute_service_action(
                    session_id, manager, privilege, action, name, cx,
                );
            }
        }
    }

    fn monitor_request_service_action(
        &mut self,
        session_id: SessionId,
        manager: ServiceManagerKind,
        action: ServiceAction,
        name: String,
        cx: &mut Context<Self>,
    ) {
        if !self.monitor_session_connected(session_id, cx) || !action.supported_by(manager) {
            return;
        }
        let privilege = match self.monitor_source_kind(session_id) {
            Some(MonitorSourceKind::Ssh) => self
                .monitor
                .get(session_id)
                .map(|s| s.service_privilege)
                .unwrap_or_default(),
            _ => ServicePrivilege::CurrentUser,
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        if state.service_action_busy || state.sample_predates_connection(MonitorTab::Services) {
            return;
        }
        state.pending_confirm = Some(MonitorConfirm::ServiceAction {
            manager,
            privilege,
            action,
            name,
        });
        cx.notify();
    }

    fn monitor_execute_service_action(
        &mut self,
        session_id: SessionId,
        manager: ServiceManagerKind,
        privilege: ServicePrivilege,
        action: ServiceAction,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let connection = self
            .monitor
            .ensure(session_id, &self.monitor_prefs)
            .connection_generation;
        #[cfg(test)]
        {
            self.monitor
                .service_action_log
                .push((manager, name.clone(), action, privilege));
            if let Some(result) = self.monitor.service_action_mock_result.clone() {
                let ux = monitor_ux_for(self.workspace.locale());
                let action_label = service_action_label(action, ux);
                self.monitor_finish_service_op(
                    session_id,
                    connection,
                    action_label,
                    &name,
                    Ok(result),
                    cx,
                );
                return;
            }
        }

        let rx = match self.monitor_source(session_id, cx) {
            Some(MonitorSource::Ssh(transport)) => {
                let unit = name.clone();
                spawn_monitor_op(async move {
                    run_service_action(
                        &transport,
                        &unit,
                        action,
                        privilege,
                        DEFAULT_MONITOR_TIMEOUT,
                        None,
                    )
                    .await
                })
            }
            Some(MonitorSource::Local(_)) => {
                let unit = name.clone();
                spawn_monitor_op(async move {
                    run_local_service_action(manager, &unit, action, DEFAULT_MONITOR_TIMEOUT).await
                })
            }
            None => return,
        };
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        state.service_action_busy = true;
        state.service_notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                let action_label = service_action_label(action, ux);
                view.monitor_finish_service_op(
                    session_id,
                    connection,
                    action_label,
                    &name,
                    outcome,
                    cx,
                );
            });
        })
        .detach();
    }

    fn monitor_finish_service_op(
        &mut self,
        session_id: SessionId,
        connection: u64,
        action_label: &str,
        target: &str,
        outcome: Result<Result<(), MonitorError>, oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        let ux = monitor_ux_for(self.workspace.locale());
        let Some(state) = self.monitor.action_state(session_id, connection) else {
            return;
        };
        state.service_action_busy = false;
        let should_refresh = match outcome {
            Ok(Ok(())) => {
                state.service_notice = Some((
                    Tone::Positive,
                    copy::fill(
                        ux.action_done,
                        &[("action", action_label), ("target", target)],
                    ),
                ));
                state.active_tab == MonitorTab::Services
            }
            Ok(Err(error)) => {
                state.service_notice = Some((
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
                false
            }
            Err(_) => {
                state.service_notice = Some((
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
                false
            }
        };
        if should_refresh {
            self.monitor_dispatch_probe(session_id, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    /// Width the monitor is drawn at: docked beside the terminal, the whole window when
    /// it replaces the terminal in a narrow one, or the full-screen page's sheet (R3, R8).
    fn monitor_surface_width(&self, metrics: Metrics) -> Pixels {
        if self.workspace.destination() == Destination::Monitor {
            self.viewport_width
                - self.workbench_left_inline_width()
                - monitor_page_inset(metrics) * 2.0
        } else {
            self.right_dock_tool_width(DockTool::Monitor)
        }
    }

    /// Whether the cards stand in two columns (R8).
    fn monitor_two_columns(&self, metrics: Metrics) -> bool {
        self.monitor_surface_width(metrics) >= metrics.scale(MONITOR_TWO_COLUMN_WIDTH)
    }

    /// The process table's columns at the width it is drawn at (R3, R8).
    fn monitor_process_columns(&self, metrics: Metrics) -> ProcessColumns {
        let width = self.monitor_surface_width(metrics);
        if width >= metrics.scale(MONITOR_WIDE_TABLE_WIDTH) {
            ProcessColumns::Wide
        } else if width >= metrics.scale(PROCESS_REGULAR_MIN_WIDTH) {
            ProcessColumns::Regular
        } else {
            ProcessColumns::Narrow
        }
    }

    /// Makes a monitor control reachable with Tab and pressable with Enter or Space. The
    /// ring shows only while the keyboard is in use, so a click leaves no mark.
    pub(super) fn monitor_stop(&self, control: Stateful<Div>) -> Stateful<Div> {
        let ring = !self.pointer_input;
        control.tab_stop(true).focusable().focus(move |style| {
            if ring {
                style.shadow(vec![BoxShadow {
                    color: theme::swatch(palette::FOCUS_RING).into(),
                    offset: point(Pixels::ZERO, Pixels::ZERO),
                    blur_radius: Pixels::ZERO,
                    spread_radius: px(FOCUS_RING_SPREAD),
                }])
            } else {
                style
            }
        })
    }

    /// Tab and Shift+Tab walk the monitor's controls while the keyboard is in it, round
    /// and round: the tab strip's own stops are stepped over.
    fn monitor_tab_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if event.keystroke.key != "tab" || modifiers.control || modifiers.alt || modifiers.platform
        {
            return;
        }
        if self.monitor_row_menu_open() {
            // The menu is walked with the arrows; Tab must not reach what is under it.
            cx.stop_propagation();
            return;
        }
        let surface = self.destination_focus(Destination::Monitor).clone();
        for _ in 0..MAX_TAB_STEPS {
            if modifiers.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            if surface.contains_focused(window, cx) {
                break;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Up and Down move the chosen row of a table, and the find shortcut goes to the filter,
    /// when no field took the key.
    fn monitor_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.active else {
            return;
        };
        if self.monitor_row_menu_open() {
            return;
        }
        if crate::app::terminal::is_menu_key(&event.keystroke) {
            if self.open_monitor_chosen_menu(id, window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        let fullscreen = self.workspace.destination() == Destination::Monitor;
        let modifiers = &event.keystroke.modifiers;
        let Some(state) = self.monitor.get_mut(id) else {
            return;
        };
        let key = event.keystroke.key.as_str();
        if key == "f" && modifiers.number_of_modifiers() == 1 && modifiers.secondary() {
            let field = match state.active_tab {
                MonitorTab::Resources => None,
                MonitorTab::Processes => self.monitor_process_filter_field.as_ref(),
                MonitorTab::Ports => self.monitor_ports_filter_field.as_ref(),
                MonitorTab::Containers => self.monitor_container_filter_field.as_ref(),
                MonitorTab::Services => self.monitor_services_filter_field.as_ref(),
            };
            if let Some(field) = field {
                window.focus(field.read(cx).focus_handle());
                cx.stop_propagation();
            }
            return;
        }
        if state.active_tab == MonitorTab::Ports
            && modifiers.number_of_modifiers() == 0
            && matches!(key, "pageup" | "pagedown" | "home" | "end")
            && !state.port_list.is_empty()
            && !self
                .monitor_ports_filter_field
                .as_ref()
                .is_some_and(|field| field.read(cx).focus_handle().is_focused(window))
        {
            let handle = state
                .port_list
                .scroll(fullscreen)
                .0
                .borrow()
                .base_handle
                .clone();
            if crate::app::scrollbar::scroll_by_key(Pixels::ZERO, &handle, key, window) {
                cx.stop_propagation();
            }
            return;
        }
        if modifiers.number_of_modifiers() != 0 || !matches!(key, "up" | "down") {
            return;
        }
        if state.active_tab != MonitorTab::Processes {
            if state.step_selection(key == "down", fullscreen) {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let (row, pid) = {
            let list = state.process_list();
            let pids: Vec<u32> = list.rows.iter().map(|(_, p)| p.pid).collect();
            let Some(last) = pids.len().checked_sub(1) else {
                return;
            };
            let current = pids.iter().position(|&pid| Some(pid) == state.selected_pid);
            let next = match (current, key) {
                (None, _) => 0,
                (Some(row), "up") => row.saturating_sub(1),
                (Some(row), _) => (row + 1).min(last),
            };
            (next, pids[next])
        };
        if state.selected_pid != Some(pid) {
            state.selected_pid = Some(pid);
            if state.open_dropdown == Some(MonitorDropdown::ProcessActions) {
                state.open_dropdown = None;
            }
        }
        state
            .processes_scroll
            .handle(fullscreen)
            .scroll_to_item(row);
        cx.stop_propagation();
        cx.notify();
    }

    /// What the panel watches, in words: "This Mac"/"This PC"/"本机" or the SSH tab's
    /// host name (R1).
    fn monitor_target_label(&self, session_id: SessionId, kind: MonitorSourceKind) -> String {
        let ux = monitor_ux_for(self.workspace.locale());
        match kind {
            MonitorSourceKind::Local => {
                if cfg!(target_os = "macos") {
                    ux.target_local_mac.to_owned()
                } else {
                    ux.target_local_pc.to_owned()
                }
            }
            MonitorSourceKind::Ssh => self
                .workspace
                .session(session_id)
                .map(|session| session.title().to_owned())
                .unwrap_or_default(),
        }
    }

    /// Renders the docked or narrow-window Monitor side panel.
    pub(super) fn monitor_side_panel(&mut self, cx: &mut Context<Self>) -> Div {
        self.monitor_surface(false, cx)
    }

    /// Renders the full-screen monitor: the panel's own body on the sheet the AI and
    /// Notes pages use (R8).
    pub(super) fn monitor_fullscreen_page(&mut self, cx: &mut Context<Self>) -> Div {
        let surface = self.monitor_surface(true, cx).overflow_hidden();
        div()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "monitor.fullscreen".to_owned())
            .child(super::workspace_page(
                surface,
                Some("monitor.fullscreen.sheet"),
            ))
    }

    /// The monitor itself, the same beside the terminal and in full screen (R8).
    fn monitor_surface(&mut self, fullscreen: bool, cx: &mut Context<Self>) -> Div {
        self.ensure_monitor_filter_fields(cx);
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);

        let width = self.monitor_surface_width(metrics);
        let narrow = width < metrics.scale(MONITOR_NARROW_WIDTH);
        let container_filter = if width < metrics.scale(CONTAINER_FILTER_FULL_LABEL_MIN_WIDTH) {
            ux.filter_short
        } else {
            ux.container_filter_placeholder
        };
        let service_filter = if narrow {
            ux.filter_short
        } else {
            wb.monitor_services_filter_placeholder
        };
        if let Some(field) = self.monitor_process_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(ux.process_filter_placeholder, cx);
            });
        }
        if let Some(field) = self.monitor_ports_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(wb.monitor_ports_filter_placeholder, cx);
            });
        }
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(container_filter, cx);
            });
        }
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(service_filter, cx);
            });
        }

        let panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            // Its cards stand on the ground of a page, beside a terminal as well.
            .bg(theme::swatch(super::PAGE_FLOOR))
            .track_focus(self.destination_focus(Destination::Monitor))
            .capture_key_down(cx.listener(Self::monitor_tab_key))
            .on_key_down(cx.listener(Self::monitor_list_key))
            .debug_selector(move || {
                if fullscreen {
                    "monitor.surface".to_owned()
                } else {
                    "monitor.side_panel".to_owned()
                }
            });

        let Some((session_id, kind)) = self
            .active
            .and_then(|id| self.monitor_source_kind(id).map(|kind| (id, kind)))
        else {
            return panel
                .child(self.monitor_panel_header(None, false, fullscreen, metrics, cx))
                .child(
                    div()
                        .flex_1()
                        .p(metrics.space(spacing::SNUG))
                        .when(fullscreen, |hint| {
                            hint.px(metrics.space(components::PAGE_MARGIN))
                        })
                        .whitespace_normal()
                        .text_size(metrics.label_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(ux.ssh_only_hint),
                );
        };

        let connected = self.monitor_session_connected(session_id, cx);
        // Display-only fixtures have no transport. This flag only affects the
        // monitor's rendering and never grants a probe or action permission.
        #[cfg(feature = "ui-capture")]
        let connected = connected || self.monitor.frozen;
        let state = self.monitor.ensure(session_id, &self.monitor_prefs);
        let active_tab = state.active_tab;
        let pending_confirm = state.pending_confirm.clone();
        let header =
            self.monitor_panel_header(Some((session_id, kind)), connected, fullscreen, metrics, cx);

        let body: AnyElement = match active_tab {
            MonitorTab::Resources => self
                .monitor_resources_view(session_id, kind, connected, fullscreen, metrics, cx)
                .into_any_element(),
            MonitorTab::Processes => self
                .monitor_processes_view(session_id, kind, connected, fullscreen, metrics, cx)
                .into_any_element(),
            MonitorTab::Ports => self
                .monitor_ports_view(session_id, kind, connected, fullscreen, metrics, cx)
                .into_any_element(),
            MonitorTab::Containers => self
                .monitor_containers_view(session_id, kind, connected, fullscreen, metrics, cx)
                .into_any_element(),
            MonitorTab::Services => self
                .monitor_services_view(session_id, kind, connected, fullscreen, metrics, cx)
                .into_any_element(),
        };

        let panel = panel.child(header);
        // What is under the header keeps the panel's own margins; the page's are wider.
        let mut content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(fullscreen, |content| {
                content.px(monitor_page_inset(metrics))
            });
        if let Some(state) = self.monitor.get(session_id) {
            if state.open_dropdown == Some(MonitorDropdown::Interval) {
                content =
                    content.child(
                        div()
                            .flex_none()
                            .px(metrics.space(spacing::SNUG))
                            .pt(metrics.space(spacing::HAIRLINE))
                            .pb(metrics.space(spacing::TIGHT))
                            .child(self.monitor_timing_menu(
                                session_id, kind, state, connected, metrics, cx,
                            )),
                    );
            }
            // Without a sample the tab itself says why it is empty.
            if connected
                && state.paused
                && state.last_error.is_none()
                && state.sampled_at_ms(active_tab).is_some()
            {
                content = content.child(self.monitor_paused_note(metrics, cx));
            }
        }
        if let Some(confirm) = pending_confirm {
            content = content
                .child(self.monitor_confirm_bar(session_id, &confirm, connected, metrics, cx));
        }
        if !connected {
            content = content.child(
                div()
                    .flex_none()
                    .px(metrics.space(spacing::SNUG))
                    .pt(metrics.space(spacing::HAIRLINE))
                    .pb(metrics.space(spacing::TIGHT))
                    .child(self.monitor_disconnected_card(session_id, metrics, cx)),
            );
        }
        panel
            .child(
                content.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(body),
                ),
            )
            .children(self.monitor_row_popover(session_id, connected, cx))
    }

    /// Says that what is shown stands still, with the way on beside it (R7).
    fn monitor_paused_note(&self, metrics: Metrics, cx: &mut Context<Self>) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let note = components::card(metrics)
            .flex_row()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::SNUG))
            .py(metrics.space(spacing::NARROW))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .debug_selector(|| "monitor.paused".to_owned())
            .child(icons::icon(
                Icon::Pause,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(div().flex_1().min_w_0().child(ux.paused_note))
            .child(
                self.monitor_stop(
                    components::compact_button(ux.resume, Variant::Secondary, metrics)
                        .id("monitor.paused.resume"),
                )
                .debug_selector(|| "monitor.paused.resume".to_owned())
                .on_click(cx.listener(|view, _, _, cx| view.monitor_toggle_pause(cx))),
            );
        div()
            .flex_none()
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.space(spacing::TIGHT))
            .child(note)
    }

    /// The assistant's offer among the commands of a chosen row.
    fn monitor_ask_ai_button(
        &self,
        selector: String,
        hint: &'static str,
        metrics: Metrics,
    ) -> Stateful<Div> {
        let ux = monitor_ux_for(self.workspace.locale());
        self.monitor_stop(
            components::icon_label_button_sized(
                Icon::Sparkle,
                ux.ask_ai,
                Variant::Soft,
                components::ButtonSize::Compact,
                metrics,
            )
            .id(SharedString::from(selector.clone())),
        )
        .debug_selector(move || selector.clone())
        .tooltip(components::tooltip(hint))
    }

    /// Notes, before a frame is built, whether the monitor holds the keyboard.
    ///
    /// Any of its controls can be missing from the coming frame: the process it acted on
    /// ended or another was chosen, a menu closed, a question was answered. By the time
    /// the window reports the loss, nothing says where the keyboard was.
    pub(super) fn monitor_note_keyboard(&mut self, window: &Window, cx: &gpui::App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let surface = self.destination_focus(Destination::Monitor);
        if surface.contains(&focused, window) {
            // Read from the last frame, which was drawn for the tab still in front.
            let id = self.workspace.layout().active_session();
            self.monitor.keyboard = id.map(|id| (id, focused));
        } else if self
            .monitor
            .keyboard
            .as_ref()
            .is_some_and(|(_, held)| *held != focused)
        {
            self.monitor.keyboard = None;
        }
    }

    /// Keeps the keyboard in the monitor when the control that had it is gone, and
    /// answers whether it did. Left to the page, the keyboard would go to the terminal,
    /// and keys meant for a list would be typed into the shell.
    pub(super) fn monitor_keep_keyboard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.open_picker_kind() == Some(super::shell::PickerKind::MonitorRow)
            && !self.monitor_row_menu_open()
        {
            // The menu went with its row.
            self.open_picker = None;
        }
        let Some((id, _)) = self.monitor.keyboard.take() else {
            return false;
        };
        if self.workspace.layout().active_session() != Some(id)
            || self.palette.is_some()
            || self.has_blocking_modal(cx)
        {
            return false;
        }
        let handle = if self.active == Some(id) && self.monitor_drawn() {
            self.destination_focus(Destination::Monitor)
        } else if self.right_dock.contains(DockTool::Monitor)
            && !self.focus_mode
            && self.shows_terminal(self.workspace.destination())
        {
            // Another tool of the dock is in front, or a reconnect took the panel with
            // the pane for a while.
            &self.root_focus
        } else {
            return false;
        }
        .clone();
        window.focus(&handle);
        cx.notify();
        true
    }

    /// Opens the AI side panel with a redacted structured `@monitor` host diagnostic chip
    /// attached to the composer (never auto-sent) while keeping Monitor visible or polling
    /// in the background (R10).
    fn monitor_diagnose_host_with_ai(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled || !self.monitor_prefs.resources_enabled() {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let Some(state) = self.monitor.get(session_id) else {
            return;
        };
        let Some(snap) = state.latest_resource.as_ref() else {
            return;
        };
        let top = state.diagnostic_processes(now_unix_ms(), &self.monitor_prefs);
        let ux = monitor_ux_for(self.workspace.locale());
        let prompt = if top.is_empty() {
            ux.diagnose_metrics_prompt
        } else {
            ux.diagnose_host_prompt
        }
        .to_owned();
        let summary = format_host_monitor_summary(&target, snap, &top);
        let captured_at_ms = Some(snap.captured_at_ms);
        self.monitor_attach_monitor_to_ai(
            session_id,
            shellune_ai::MonitorContext {
                session_label: target,
                scope: shellune_ai::MonitorContextKind::Overview,
                focus: None,
                captured_at_ms,
                summary,
                unredacted: false,
            },
            prompt,
            cx,
        );
    }

    /// Opens the AI side panel with one structured `@monitor` process chip attached (R10).
    fn monitor_ask_ai_about_process(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        proc: &ProcessEntry,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let summary = format_process_monitor_summary(&target, proc);
        let captured_at_ms = self
            .monitor
            .get(session_id)
            .and_then(|st| st.sampled_at_ms(MonitorTab::Processes));
        let prompt = monitor_ux_for(self.workspace.locale())
            .diagnose_process_prompt
            .to_owned();
        self.monitor_attach_monitor_to_ai(
            session_id,
            shellune_ai::MonitorContext {
                session_label: target,
                scope: shellune_ai::MonitorContextKind::Processes,
                focus: Some(format!("PID {} · {}", proc.pid, proc.command)),
                captured_at_ms,
                summary,
                unredacted: false,
            },
            prompt,
            cx,
        );
    }

    /// Opens the AI side panel with one structured `@monitor` container chip attached (R10).
    fn monitor_ask_ai_about_container(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        container: &ContainerInfo,
        stats: Option<&ContainerLiveStats>,
        mounts: Option<&[ContainerMountSummary]>,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let summary = format_container_monitor_summary(&target, container, stats, mounts);
        let captured_at_ms = self
            .monitor
            .get(session_id)
            .and_then(|st| st.sampled_at_ms(MonitorTab::Containers));
        let cname = if container.name.is_empty() {
            container.id.clone()
        } else {
            container.name.clone()
        };
        let prompt = workbench_ux_for(self.workspace.locale())
            .monitor_ask_ai_container
            .to_owned();
        self.monitor_attach_monitor_to_ai(
            session_id,
            shellune_ai::MonitorContext {
                session_label: target,
                scope: shellune_ai::MonitorContextKind::Containers,
                focus: Some(cname),
                captured_at_ms,
                summary,
                unredacted: false,
            },
            prompt,
            cx,
        );
    }

    /// Opens the AI side panel with one structured `@monitor` listening-port chip attached (R10).
    fn monitor_ask_ai_about_port(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        port: &NetworkPortEntry,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let summary = format_port_monitor_summary(&target, port);
        let captured_at_ms = self
            .monitor
            .get(session_id)
            .and_then(|st| st.sampled_at_ms(MonitorTab::Ports));
        let focus = format!(
            "{} {}",
            port.protocol.label(),
            format_socket_endpoint(&port.local_address, port.local_port)
        );
        let prompt = workbench_ux_for(self.workspace.locale())
            .monitor_ask_ai_port
            .to_owned();
        self.monitor_attach_monitor_to_ai(
            session_id,
            shellune_ai::MonitorContext {
                session_label: target,
                scope: shellune_ai::MonitorContextKind::Ports,
                focus: Some(focus),
                captured_at_ms,
                summary,
                unredacted: false,
            },
            prompt,
            cx,
        );
    }

    /// Opens the AI side panel with one structured `@monitor` system-service chip attached (R10).
    fn monitor_ask_ai_about_service(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        manager: ServiceManagerKind,
        service: &SystemServiceEntry,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_enabled {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let summary = format_service_monitor_summary(&target, manager, service);
        let captured_at_ms = self
            .monitor
            .get(session_id)
            .and_then(|st| st.sampled_at_ms(MonitorTab::Services));
        let prompt = workbench_ux_for(self.workspace.locale())
            .monitor_ask_ai_service
            .to_owned();
        self.monitor_attach_monitor_to_ai(
            session_id,
            shellune_ai::MonitorContext {
                session_label: target,
                scope: shellune_ai::MonitorContextKind::Services,
                focus: Some(service.name.clone()),
                captured_at_ms,
                summary,
                unredacted: false,
            },
            prompt,
            cx,
        );
    }

    /// Attaches a structured `@monitor` chip to AI without auto-sending, keeping Monitor
    /// visible on wide screens or activating a 10-minute background sampling keepalive in
    /// narrow single-slot mode (R10).
    fn monitor_attach_monitor_to_ai(
        &mut self,
        session_id: SessionId,
        monitor_ctx: shellune_ai::MonitorContext,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(st) = self.monitor.get_mut(session_id)
            && !st.paused
        {
            st.background_keepalive_until_ms =
                Some(now_unix_ms().saturating_add(MONITOR_AI_KEEPALIVE_MS));
        }
        self.monitor_exit_fullscreen_to_terminal(cx);
        self.open_ai_panel(cx);
        let conv_id = self.ai_conversation_id();
        self.ai_sync_composer_draft(&conv_id, cx);
        self.ai_panel
            .push_context_chip_dedup(shellune_ai::ContextChip::Monitor(monitor_ctx));
        self.ensure_ai_prompt_field(cx);
        if let Some(area) = self.ai_panel.prompt.clone()
            && area.read(cx).text().trim().is_empty()
        {
            area.update(cx, |area, cx| area.replace_all(&prompt, cx));
        }
        self.monitor_follow_surface(cx);
        cx.notify();
    }

    /// Opens a service unit's recent logs in the terminal (SSH `journalctl` or new local
    /// terminal tab on Linux systemd) (R9, R10).
    fn monitor_open_service_logs(
        &mut self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        unit: &str,
        cx: &mut Context<Self>,
    ) {
        match kind {
            MonitorSourceKind::Ssh => {
                if let Ok(command) = service_logs_command(unit, 100, false) {
                    self.monitor_send_terminal_command(session_id, command, cx);
                }
            }
            MonitorSourceKind::Local => {
                if let Ok(args) = service_logs_args(unit, 100, false) {
                    let wb = workbench_ux_for(self.workspace.locale());
                    let title = format!("{} · {unit}", wb.monitor_tab_services);
                    let shell = shellune_core::LocalShell::new(title, "journalctl".to_owned())
                        .with_args(args);
                    #[cfg(test)]
                    {
                        self.monitor.local_launches.push(shell);
                        cx.notify();
                    }
                    #[cfg(not(test))]
                    self.start_shell(shell, cx);
                }
            }
        }
    }

    /// The options of an open inline dropdown, one row each, the current one ticked (R3).
    fn monitor_dropdown_menu(
        &self,
        selector: &'static str,
        items: Vec<(String, String, bool, MenuPick)>,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut menu = div()
            .flex()
            .flex_col()
            .flex_none()
            .p(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CANVAS))
            .debug_selector(move || selector.to_owned());
        for (label, item_selector, selected, on_pick) in items {
            let tooltip_text = label.clone();
            let debug_selector = item_selector.clone();
            menu =
                menu.child(
                    self.monitor_stop(div().id(SharedString::from(item_selector)))
                        .debug_selector(move || debug_selector.clone())
                        .flex()
                        .items_center()
                        .gap(metrics.scale(spacing::TIGHT))
                        .min_w_0()
                        .px(metrics.scale(spacing::TIGHT))
                        .py(metrics.scale(spacing::HAIRLINE))
                        .rounded(px(radius::SMALL))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(if selected {
                            palette::TEXT_PRIMARY
                        } else {
                            palette::TEXT_SECONDARY
                        }))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                        .tooltip(components::tooltip(tooltip_text))
                        .on_click(cx.listener(move |view, _, _, cx| on_pick(view, cx)))
                        .child(div().flex_none().w(metrics.small_icon_size()).when(
                            selected,
                            |slot| {
                                slot.child(icons::icon(
                                    Icon::Check,
                                    metrics.small_icon_size(),
                                    theme::swatch(palette::ACCENT),
                                ))
                            },
                        ))
                        .child(div().flex_1().min_w_0().truncate().child(label)),
                );
        }
        menu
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
        let name_or_id = |name: &str, id: &str| -> String {
            if name.is_empty() {
                id.to_owned()
            } else {
                name.to_owned()
            }
        };
        let mut warning = None;
        let (title, body, action_label) = match confirm {
            MonitorConfirm::Process {
                pid,
                name,
                command,
                action,
                sensitive,
            } => {
                if *sensitive {
                    warning = Some(match self.monitor_source_kind(session_id) {
                        Some(MonitorSourceKind::Ssh) => ux.remote_sensitive_warning,
                        _ => ux.sensitive_warning,
                    });
                }
                let pid = pid.to_string();
                match action {
                    ProcessAction::Signal(ProcessSignal::Kill) => (
                        copy::fill(ux.confirm_kill_title, &[("pid", &pid), ("name", name)]),
                        copy::fill(ux.confirm_kill_body, &[("command", command.as_str())]),
                        ux.confirm_kill_action.to_owned(),
                    ),
                    ProcessAction::Signal(signal) => (
                        copy::fill(
                            ux.confirm_signal_title,
                            &[("pid", &pid), ("name", name), ("signal", signal.name())],
                        ),
                        copy::fill(ux.confirm_signal_body, &[("command", command.as_str())]),
                        copy::fill(ux.confirm_signal_action, &[("signal", signal.name())]),
                    ),
                    ProcessAction::Terminate => (
                        copy::fill(ux.confirm_end_title, &[("pid", &pid), ("name", name)]),
                        copy::fill(ux.confirm_end_body, &[("command", command.as_str())]),
                        ux.end_process.to_owned(),
                    ),
                }
            }
            MonitorConfirm::ContainerAction {
                action: ContainerAction::ForceStop,
                id,
                name,
                ..
            } => (
                copy::fill(
                    ux.confirm_force_stop_title,
                    &[("name", &name_or_id(name, id))],
                ),
                copy::fill(ux.confirm_force_stop_body, &[("id", id.as_str())]),
                ux.confirm_proceed.to_owned(),
            ),
            MonitorConfirm::ContainerAction { id, name, .. } => (
                copy::fill(
                    ux.confirm_remove_container_title,
                    &[("name", &name_or_id(name, id))],
                ),
                copy::fill(ux.confirm_remove_container_body, &[("id", id.as_str())]),
                ux.confirm_proceed.to_owned(),
            ),
            MonitorConfirm::ImageRemove { id, reference, .. } => (
                copy::fill(
                    ux.confirm_remove_image_title,
                    &[("name", reference.as_str())],
                ),
                copy::fill(ux.confirm_remove_image_body, &[("id", id.as_str())]),
                ux.confirm_proceed.to_owned(),
            ),
            MonitorConfirm::ServiceAction {
                manager,
                action,
                name,
                ..
            } => {
                let verb = service_action_label(*action, ux);
                (
                    copy::fill(
                        ux.confirm_service_action_title,
                        &[("action", verb), ("name", name.as_str())],
                    ),
                    copy::fill(
                        ux.confirm_service_action_body,
                        &[("manager", manager.label()), ("name", name.as_str())],
                    ),
                    verb.to_owned(),
                )
            }
        };

        let target_privilege = match confirm {
            MonitorConfirm::ContainerAction {
                engine, privilege, ..
            }
            | MonitorConfirm::ImageRemove {
                engine, privilege, ..
            } => Some(format!(
                "{} · {}",
                engine.cli_name(),
                if *privilege == ContainerPrivilege::Sudo {
                    ux.privilege_sudo
                } else {
                    ux.privilege_user
                },
            )),
            MonitorConfirm::ServiceAction {
                privilege: ServicePrivilege::Sudo,
                ..
            } => Some(ux.privilege_sudo.to_owned()),
            _ => None,
        };
        let details = div()
            .id("monitor.confirm.details")
            .debug_selector(|| "monitor.confirm.details".to_owned())
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .max_h(metrics.scale(CONFIRM_DETAILS_MAX_HEIGHT))
            .overflow_scroll()
            .gap(metrics.space(spacing::HAIRLINE))
            .child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.confirm.title".to_owned())
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(body),
            );

        let question = components::inline_form(Tone::Danger, metrics)
            .debug_selector(|| "monitor.confirm".to_owned())
            .child(details)
            .when_some(target_privilege, |bar, privilege| {
                bar.child(
                    monitor_title_line(privilege, metrics)
                        .debug_selector(|| "monitor.confirm.privilege".to_owned()),
                )
            })
            .when_some(warning, |bar, warning| {
                bar.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(metrics.scale(spacing::HAIRLINE))
                        .debug_selector(|| "monitor.confirm.sensitive".to_owned())
                        .child(icons::icon(
                            Icon::AlertTriangle,
                            metrics.small_icon_size(),
                            theme::swatch(palette::DANGER),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(warning),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        self.monitor_stop(
                            components::compact_button(
                                ux.confirm_cancel,
                                Variant::Secondary,
                                metrics,
                            )
                            .id("monitor.confirm.cancel"),
                        )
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
                                self.monitor_stop(b)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.monitor_confirm_proceed(session_id, cx);
                                    }))
                            }),
                    ),
            );
        div()
            .flex_none()
            .px(metrics.space(spacing::SNUG))
            .pt(metrics.space(spacing::TIGHT))
            .child(question)
    }

    /// The one place a failed or stopped probe is explained, with Retry (R3): a temporary
    /// failure says it is retrying, a stopped one says polling stopped and why.
    #[allow(clippy::too_many_arguments)]
    fn monitor_error_card(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        failure: &MonitorFailure,
        state: &SessionMonitorState,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let local = kind == MonitorSourceKind::Local;
        let (title, detail, offer_sudo) = match failure {
            MonitorFailure::Unsupported(reason) => {
                (ux.unsupported_title.to_owned(), reason.clone(), false)
            }
            MonitorFailure::EngineNotFound(_) => (
                if local {
                    ux.local_engine_missing.to_owned()
                } else {
                    ux.container_engine_missing.to_owned()
                },
                String::new(),
                false,
            ),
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
                    !local && *privilege == ContainerPrivilege::CurrentUser,
                )
            }
            MonitorFailure::DaemonUnavailable { engine, detail } => {
                if local {
                    (
                        copy::fill(
                            ux.local_daemon_unavailable,
                            &[("engine", engine.cli_name())],
                        ),
                        detail.clone(),
                        false,
                    )
                } else {
                    (
                        copy::fill(
                            ux.container_daemon_unavailable,
                            &[("engine", engine.cli_name()), ("detail", detail.as_str())],
                        ),
                        String::new(),
                        false,
                    )
                }
            }
            MonitorFailure::Transient(reason) => (
                if state.polling_stopped {
                    ux.polling_stopped_title.to_owned()
                } else if state.paused {
                    ux.refresh_failed.to_owned()
                } else {
                    copy::fill(
                        ux.transient_error_title,
                        &[
                            ("count", &state.consecutive_failures.to_string()),
                            ("max", &MAX_CONSECUTIVE_FAILURES.to_string()),
                        ],
                    )
                },
                if state.polling_stopped {
                    format!("{reason}\n{}", ux.polling_stopped_hint)
                } else {
                    reason.clone()
                },
                false,
            ),
        };

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if connected {
            let retry = if offer_sudo {
                Variant::Ghost
            } else {
                Variant::Secondary
            };
            actions = actions.child(
                self.monitor_stop(
                    components::compact_button(ux.retry, retry, metrics).id("monitor.retry"),
                )
                .debug_selector(|| "monitor.retry".to_owned())
                .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx))),
            );
            if offer_sudo {
                actions = actions.child(
                    self.monitor_stop(
                        components::compact_button(ux.privilege_sudo, Variant::Ghost, metrics)
                            .id("monitor.containers.switch_sudo"),
                    )
                    .debug_selector(|| "monitor.containers.switch_sudo".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let state = view.monitor.ensure(session_id, &view.monitor_prefs);
                        if state.set_container_target(state.engine_pref, ContainerPrivilege::Sudo) {
                            view.monitor_sync_polling(true, cx);
                            cx.notify();
                        }
                    })),
                );
            }
        }

        let stopped = state.polling_stopped;
        let tone = if stopped { Tone::Danger } else { Tone::Warning };
        components::banner(tone, metrics)
            .debug_selector(move || {
                if stopped {
                    "monitor.error.stopped".to_owned()
                } else {
                    "monitor.error.transient".to_owned()
                }
            })
            .child(
                div()
                    .debug_selector(|| "monitor.error".to_owned())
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

    /// Says the session is gone and that the data below is the last there was, and offers
    /// to connect it again where that can help (R7, R8).
    fn monitor_disconnected_card(
        &self,
        session_id: SessionId,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let reconnect = self.may_reconnect_session(session_id).then(|| {
            div().flex().child(
                self.monitor_stop(
                    components::compact_button(
                        self.strings().session_reconnect,
                        Variant::Primary,
                        metrics,
                    )
                    .id("monitor.reconnect"),
                )
                .debug_selector(|| "monitor.reconnect".to_owned())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.monitor_reconnect(session_id, window, cx);
                })),
            )
        });
        monitor_disconnected_card(ux, metrics).children(reconnect)
    }

    /// Connects the monitored session again. Its progress, and a password it may ask
    /// for, are shown in its tab, so the full screen goes back beside the terminal first.
    fn monitor_reconnect(&mut self, id: SessionId, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.destination() == Destination::Monitor {
            self.dock_fullscreen_to_side_panel(SessionSidePanel::Monitor, window, cx);
        }
        self.reconnect_session(id, cx);
    }

    /// The single notice a sub-tab shows above its data: the last failure (R3 "only one
    /// place"). A lost session is said once for the whole monitor instead.
    fn monitor_problem(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !connected {
            return None;
        }
        let state = self.monitor.get(session_id)?;
        let failure = state.last_error.as_ref()?;
        Some(self.monitor_error_card(session_id, kind, failure, state, connected, metrics, cx))
    }

    // -----------------------------------------------------------------------
    // Capture fixtures (ui-capture)
    // -----------------------------------------------------------------------

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_session_metrics(&mut self) {
        if let Some(id) = self.bar_session()
            && self.monitor_source_kind(id).is_some()
            && self
                .monitor
                .get(id)
                .is_none_or(|st| st.latest_resource.is_none())
        {
            let (snapshot, _) = capture_monitor_fixture(now_unix_ms());
            self.monitor
                .ensure(id, &self.monitor_prefs)
                .apply_resource_snapshot(snapshot);
        }
    }

    /// Opens the Monitor beside the active display-only terminal on `tab`, holding a minute of
    /// fixed resource samples and a process list. Polling is frozen so nothing of this machine is
    /// sampled into the shot (ADR-3).
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_state(
        &mut self,
        tab: MonitorTab,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture_monitor_fixture_state(tab, fullscreen, cx)
    }

    /// Puts the shown monitor into one of the states in which it stops sampling: paused
    /// by hand, or stopped after repeated failures.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_stopped(&mut self, paused: bool, cx: &mut Context<Self>) {
        let Some(id) = self.active else {
            return;
        };
        let state = self.monitor.ensure(id, &self.monitor_prefs);
        if paused {
            state.paused = true;
        } else {
            while !state.polling_stopped {
                state.apply_failure_for_tab(
                    state.active_tab,
                    MonitorFailure::Transient("the probe timed out after 10 s".to_owned()),
                    now_unix_ms(),
                );
            }
        }
        cx.notify();
    }

    /// Draws the monitor of a session without a transport as disconnected. Nothing is
    /// sampled: only a connected session is.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_disconnected(&mut self, cx: &mut Context<Self>) {
        self.monitor.frozen = false;
        cx.notify();
    }

    /// Gives the session in front a fixture sample whose processor is high, with the
    /// monitor closed, so the bar under the terminal has a reading to name (R2).
    #[cfg(feature = "ui-capture")]
    pub fn capture_high_usage(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let id = self
            .active
            .ok_or_else(|| "no session is active for the monitor".to_owned())?;
        self.monitor.frozen = true;
        let (mut snapshot, _) = capture_monitor_fixture(now_unix_ms());
        snapshot.cpu_percent = Some(96.2);
        self.monitor
            .ensure(id, &self.monitor_prefs)
            .apply_resource_snapshot(snapshot);
        cx.notify();
        Ok(())
    }

    /// The same samples with the cards of the processor and the disk open: every core, and
    /// what the block devices read and write.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_trends(
        &mut self,
        tab: MonitorTab,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture_monitor_fixture_state(tab, fullscreen, cx)?;
        if let Some(state) = self.active.and_then(|id| self.monitor.get_mut(id)) {
            state.toggle_section(MonitorChartKind::Cpu);
            state.toggle_section(MonitorChartKind::Disk);
        }
        Ok(())
    }

    /// The monitor right after it was opened: one sample, so no trend yet.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_first_sample(
        &mut self,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.capture_monitor_fixture_state(MonitorTab::Resources, fullscreen, cx)?;
        if let Some(state) = self.active.and_then(|id| self.monitor.get_mut(id)) {
            state.sampler = Default::default();
            state.apply_extended_resource_snapshot(capture_monitor_sample(now_unix_ms(), 23.4));
        }
        Ok(())
    }

    #[cfg(feature = "ui-capture")]
    fn capture_monitor_fixture_state(
        &mut self,
        tab: MonitorTab,
        fullscreen: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let id = self
            .active
            .ok_or_else(|| "no session is active for the monitor".to_owned())?;
        self.monitor.frozen = true;
        self.show_side_panel_tab(SessionSidePanel::Monitor, cx);
        if self.session_side_panel != Some(SessionSidePanel::Monitor) {
            return Err("the monitor panel did not open beside the terminal".to_owned());
        }
        let now = now_unix_ms();
        let (_, processes) = capture_monitor_fixture(now);
        let state = self.monitor.ensure(id, &self.monitor_prefs);
        state.select_tab(tab);
        let cpu = [
            12., 16., 13., 10., 28., 32., 24., 14., 18., 45., 67., 55., 27., 21., 23., 20., 30.,
            44., 39., 29.,
        ];
        for (idx, pct) in cpu.iter().enumerate() {
            let mut earlier = capture_monitor_sample(now - (cpu.len() - idx) as u64 * 3_000, *pct);
            if let Some(memory) = earlier.base.memory.as_mut() {
                memory.usage_percent -= [6., 5., 3., 2., 0.][idx / 4];
            }
            let wave = f64::from(cpu[(idx + 2) % cpu.len()]);
            if let Some(net) = earlier.base.net.first_mut() {
                net.rx_bytes_per_sec = Some(wave * 48_000.);
                net.tx_bytes_per_sec = Some(f64::from(*pct) * 12_000.);
            }
            if let MonitorModuleStatus::Available(rates) = &mut earlier.disk_io {
                rates[0].read_bytes_per_sec = Some(f64::from(*pct) * 900_000.);
                rates[0].write_bytes_per_sec = Some(wave * 260_000.);
            }
            state.apply_extended_resource_snapshot(earlier);
        }
        state.apply_extended_resource_snapshot(capture_monitor_sample(now, 23.4));
        state.apply_processes(processes);
        state.selected_pid = Some(4242);
        capture_monitor_module(state, tab)?;
        if fullscreen {
            // The wide tables also show what a chosen row offers.
            state.step_selection(true, true);
            self.open_fullscreen_destination(Destination::Monitor, cx);
            if !self.monitor_fullscreen_drawn() {
                return Err("the monitor did not expand to full screen".to_owned());
            }
        }
        cx.notify();
        Ok(())
    }

    /// The Monitor is drawn on `tab` with the fixture in it, beside the terminal or in
    /// full screen.
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_ready(&self, tab: MonitorTab, fullscreen: bool) -> Result<(), String> {
        let drawn = if fullscreen {
            self.monitor_fullscreen_drawn()
        } else {
            self.monitor_side_panel_drawn()
        };
        if !drawn {
            return Err("the monitor is not drawn where the scenario shows it".to_owned());
        }
        let state = self
            .active
            .and_then(|id| self.monitor.get(id))
            .ok_or_else(|| "the monitor has no state for the session".to_owned())?;
        if state.active_tab != tab {
            return Err(format!(
                "the monitor shows {:?}, not {tab:?}",
                state.active_tab
            ));
        }
        if state.latest_resource.is_none() || state.processes.is_empty() {
            return Err("the monitor fixture is not loaded".to_owned());
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub fn monitor_side_panel_open_for_test(&self) -> bool {
        self.monitor_side_panel_drawn()
    }

    #[cfg(test)]
    pub fn monitor_fullscreen_for_test(&self) -> bool {
        self.monitor_fullscreen_drawn()
    }

    #[cfg(test)]
    pub fn monitor_probe_count_for_test(&self) -> usize {
        self.monitor.probe_dispatch_count
    }

    #[cfg(test)]
    pub fn monitor_process_action_count_for_test(&self) -> usize {
        self.monitor.process_action_count
    }

    /// Has the monitor take a scripted SSH session for a connected one.
    #[cfg(test)]
    pub(crate) fn set_monitor_ssh_connected_for_test(&mut self) {
        self.monitor_ssh_connected_in_test = true;
    }

    #[cfg(test)]
    pub fn monitor_state_mut_for_test(
        &mut self,
        session_id: SessionId,
    ) -> &mut SessionMonitorState {
        self.monitor.ensure(session_id, &self.monitor_prefs)
    }

    #[cfg(test)]
    pub fn monitor_state_for_test(&self, session_id: SessionId) -> Option<&SessionMonitorState> {
        self.monitor.get(session_id)
    }

    #[cfg(test)]
    pub fn monitor_poll_timer_session_for_test(&self) -> Option<SessionId> {
        self.monitor.poll_timer_session
    }

    #[cfg(test)]
    pub fn set_monitor_status_pill_for_test(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_monitor_status_pill_enabled(enabled, cx);
    }
}

// ---------------------------------------------------------------------------
// Pure rendering helpers
// ---------------------------------------------------------------------------

/// A fixed resource snapshot and process list for capture shots: a believable
/// workstation, nothing read from the machine running the capture.
#[cfg(feature = "ui-capture")]
fn capture_monitor_fixture(
    now_ms: u64,
) -> (shellune_ssh::monitor::ResourceSnapshot, Vec<ProcessEntry>) {
    let gib = 1024 * 1024 * 1024_u64;
    let snapshot = shellune_ssh::monitor::ResourceSnapshot {
        captured_at_ms: now_ms.saturating_sub(2_000),
        host: HostSystemInfo {
            hostname: Some("studio-workstation".to_owned()),
            os_name: Some("macOS 15.2".to_owned()),
            kernel: Some("Darwin 24.2.0".to_owned()),
            arch: Some("arm64".to_owned()),
            uptime_secs: Some(273_600),
            load_avg: Some([2.14, 1.88, 1.65]),
            cpu_cores: Some(12),
        },
        cpu_percent: Some(23.4),
        cpu_breakdown: None,
        memory: Some(MemoryUsage {
            total_bytes: 32 * gib,
            used_bytes: 19 * gib,
            available_bytes: 13 * gib,
            cached_bytes: Some(4 * gib),
            usage_percent: 59.4,
        }),
        swap: Some(shellune_ssh::monitor::SwapUsage {
            total_bytes: 4 * gib,
            used_bytes: gib / 2,
            usage_percent: 12.5,
        }),
        disks: vec![
            DiskMountUsage {
                filesystem: "/dev/disk3s1s1".to_owned(),
                mount_point: "/".to_owned(),
                total_bytes: 994 * gib,
                used_bytes: 612 * gib,
                available_bytes: 382 * gib,
                usage_percent: 61.6,
            },
            DiskMountUsage {
                filesystem: "/dev/disk5s1".to_owned(),
                mount_point: "/Volumes/Backup".to_owned(),
                total_bytes: 1863 * gib,
                used_bytes: 1720 * gib,
                available_bytes: 143 * gib,
                usage_percent: 92.3,
            },
        ],
        net: vec![NetInterfaceRate {
            name: "en0".to_owned(),
            rx_bytes_total: 48 * gib,
            tx_bytes_total: 9 * gib,
            rx_bytes_per_sec: Some(1_843_200.0),
            tx_bytes_per_sec: Some(204_800.0),
        }],
    };
    let process =
        |pid: u32, user: &str, cpu: Option<f32>, mem: f32, rss: u64, name: &str, cmd: &str| {
            ProcessEntry {
                pid,
                ppid: Some(1),
                user: user.to_owned(),
                state: "S".to_owned(),
                cpu_percent: cpu,
                mem_percent: Some(mem),
                rss_kib: Some(rss),
                elapsed: Some("02:14:33".to_owned()),
                command: name.to_owned(),
                command_line: cmd.to_owned(),
            }
        };
    let processes = vec![
        process(
            4242,
            "dev",
            Some(38.2),
            4.1,
            1_380_000,
            "cargo",
            "cargo test --workspace --all-features",
        ),
        process(
            812,
            "dev",
            Some(12.7),
            6.3,
            2_100_000,
            "node",
            "node /usr/local/bin/vite --host",
        ),
        process(
            1337,
            "dev",
            Some(4.5),
            1.2,
            402_000,
            "postgres",
            "postgres -D /usr/local/var/postgres",
        ),
        process(1, "root", None, 0.1, 18_000, "launchd", "/sbin/launchd"),
    ];
    (snapshot, processes)
}

/// One sample of [`capture_monitor_fixture`]'s workstation with the processor at `cpu`, its
/// cores and its block devices.
#[cfg(feature = "ui-capture")]
fn capture_monitor_sample(
    now_ms: u64,
    cpu: f32,
) -> shellune_core::monitor::ExtendedResourceSnapshot {
    use shellune_core::monitor::{CpuBreakdown, CpuCoreUsage, DiskIoRate};

    let (mut base, _) = capture_monitor_fixture(now_ms);
    base.cpu_percent = Some(cpu);
    base.cpu_breakdown = Some(CpuBreakdown {
        user_percent: cpu * 0.7,
        system_percent: cpu * 0.25,
        iowait_percent: cpu * 0.05,
    });
    let cores = [
        1.9, 1.6, 1.3, 1.1, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4, 0.3, 0.2_f32,
    ];
    let cpu_cores = cores
        .iter()
        .enumerate()
        .map(|(index, share)| CpuCoreUsage {
            core_index: u32::try_from(index).unwrap_or_default(),
            label: format!("cpu{index}"),
            usage_percent: Some((cpu * share).min(100.0)),
            user_percent: None,
            system_percent: None,
            iowait_percent: None,
        })
        .collect();
    let gib = 1024 * 1024 * 1024_u64;
    let device = |name: &str, read: f64, write: f64, busy: f32| DiskIoRate {
        device: name.to_owned(),
        read_bytes_total: 812 * gib,
        write_bytes_total: 377 * gib,
        read_bytes_per_sec: Some(read),
        write_bytes_per_sec: Some(write),
        busy_percent: Some(busy),
        active: read > 0.0,
    };
    shellune_core::monitor::ExtendedResourceSnapshot {
        base,
        cpu_cores: MonitorModuleStatus::Available(cpu_cores),
        disk_io: MonitorModuleStatus::Available(vec![
            device("disk0", 21_600_000.0, 6_400_000.0, 18.0),
            device("disk5", 0.0, 0.0, 0.0),
        ]),
    }
}

/// Display-only runtime data. These strings are parsed entirely in memory.
#[cfg(feature = "ui-capture")]
fn capture_monitor_module(state: &mut SessionMonitorState, tab: MonitorTab) -> Result<(), String> {
    use shellune_core::monitor::{
        ContainerOverview, SystemServiceOverview, parse_container_stats, parse_ss_ports,
        parse_systemd_units,
    };
    match tab {
        MonitorTab::Resources | MonitorTab::Processes => {}
        MonitorTab::Ports => state.apply_ports(MonitorModuleStatus::Available(parse_ss_ports(
            r#"tcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:(("sshd",pid=505,fd=3))
tcp LISTEN 0 512 [::]:443 [::]:* users:(("nginx",pid=643,fd=4))
tcp LISTEN 0 128 127.0.0.1:5432 0.0.0.0:* users:(("postgres",pid=1337,fd=8))
tcp LISTEN 0 128 127.0.0.1:5173 0.0.0.0:* users:(("node",pid=812,fd=9))
udp UNCONN 0 0 127.0.0.53:53 0.0.0.0:* users:(("systemd-resolved",pid=599,fd=2))"#,
        ))),
        MonitorTab::Services => {
            state.apply_services(MonitorModuleStatus::Available(SystemServiceOverview {
                manager: ServiceManagerKind::Systemd,
                services: parse_systemd_units(
                    "nginx.service loaded active running Nginx HTTP server
postgresql.service loaded active running PostgreSQL database server
redis.service loaded failed failed Redis cache
backup.service loaded inactive dead Daily workspace backup
systemd-resolved.service loaded active running Network name resolution",
                ),
            }))
        }
        MonitorTab::Containers => {
            let containers = [
                (
                    "cb91e241c633",
                    "api",
                    "staging/api:2026.12",
                    "running",
                    "Up 3 hours",
                    "0.0.0.0:8443->443/tcp",
                ),
                (
                    "606c277b113f",
                    "postgres",
                    "postgres:17",
                    "running",
                    "Up 2 days",
                    "127.0.0.1:5432->5432/tcp",
                ),
                (
                    "0d40a77c1c23",
                    "cache",
                    "redis:7",
                    "exited",
                    "Exited (1) 9 minutes ago",
                    "",
                ),
            ]
            .into_iter()
            .map(|(id, name, image, status, uptime, ports)| ContainerInfo {
                id: id.into(),
                name: name.into(),
                image: image.into(),
                state: status.into(),
                status: uptime.into(),
                ports: ports.into(),
                created: "2 days ago".into(),
            })
            .collect();
            let stats = parse_container_stats(r#"{"ID":"cb91e241c633","Name":"api","CPUPerc":"12.4%","MemUsage":"320MiB / 2GiB","MemPerc":"15.6%","NetIO":"1.5MB / 500kB","BlockIO":"4MiB / 8MiB"}
{"ID":"606c277b113f","Name":"postgres","CPUPerc":"3.8%","MemUsage":"96MiB / 1GiB","MemPerc":"9.4%","NetIO":"2MB / 900kB","BlockIO":"6MiB / 2MiB"}"#).map_err(|e| e.to_string())?;
            state.apply_containers_with_runtime((
                ContainerOverview {
                    engine: ContainerEngine::Docker,
                    privilege: ContainerPrivilege::CurrentUser,
                    containers,
                    images: vec![],
                    networks: vec![],
                    volumes: vec![],
                },
                ContainerRuntimeDetails {
                    stats: MonitorModuleStatus::Available(stats),
                    ..ContainerRuntimeDetails::default()
                },
            ));
        }
    }
    Ok(())
}

/// What a dropdown row does when picked.
type MenuPick = Box<dyn Fn(&mut ShelluneView, &mut Context<ShelluneView>)>;

/// One container command run against the session's engine.
enum ContainerOp {
    Action(ContainerAction, String),
    RemoveImage(String),
}

/// A throughput with the panel's one missing-value placeholder (R3).
fn rate_text(rate: Option<f64>, placeholder: &str) -> String {
    if rate.is_some_and(|v| v.is_finite() && v >= 0.0) {
        format_rate(rate)
    } else {
        placeholder.to_owned()
    }
}

/// A compact dropdown trigger: the current value, truncated, and a chevron (R3).
fn monitor_dropdown_trigger(
    selector: &'static str,
    label: String,
    open: bool,
    metrics: Metrics,
) -> Stateful<Div> {
    components::select_trigger(
        label,
        None,
        open,
        true,
        components::TriggerShape {
            quiet: true,
            ..Default::default()
        },
        metrics,
    )
    .text_size(metrics.caption_size())
    .id(selector)
    .debug_selector(move || selector.to_owned())
}

/// The track a group of [`monitor_choice`]s sits in.
/// The group stays on one line and the row around it wraps instead.
fn monitor_choices(metrics: Metrics) -> Div {
    components::segmented(metrics)
}

/// A single short option in an inline group, using one shared selection style.
fn monitor_choice(
    selector: String,
    label: impl Into<SharedString>,
    active: bool,
    metrics: Metrics,
) -> Stateful<Div> {
    components::segment(label, active, metrics)
        .h(metrics.hit_target().min(px(theme::HIT_TARGET)))
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .justify_center()
        .whitespace_nowrap()
        .px(metrics.space(spacing::TIGHT))
        .text_size(metrics.caption_size())
}

/// A paused tab with no samples will stay empty until a deliberate user action.
fn monitor_waiting(
    state: &SessionMonitorState,
    rows: usize,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    if state.paused && !state.in_flight {
        monitor_empty_row(ux.paused_empty, metrics)
            .debug_selector(|| "monitor.paused.empty".to_owned())
    } else {
        monitor_placeholders(rows, metrics)
    }
}

/// Grey placeholder rows of a fixed height shown before the first sample (R3).
fn monitor_placeholders(rows: usize, metrics: Metrics) -> Div {
    let mut column = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(metrics.scale(spacing::TIGHT))
        .debug_selector(|| "monitor.placeholder".to_owned());
    for _ in 0..rows {
        column = column.child(
            div()
                .h(metrics.scale(PLACEHOLDER_ROW_HEIGHT))
                .w_full()
                .rounded(px(radius::SMALL))
                .bg(theme::swatch(palette::SURFACE_HOVER)),
        );
    }
    column
}

/// How much further in the content of the full screen starts than that of the panel, so
/// that its words stand under the page's title (R7).
fn monitor_page_inset(metrics: Metrics) -> Pixels {
    metrics.space(components::PAGE_MARGIN - spacing::SNUG)
}

fn monitor_state_label(label: impl Into<SharedString>, tone: Tone, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(metrics.space(spacing::TIGHT))
        .text_size(metrics.caption_size())
        .text_color(tone.text())
        .child(components::status_dot(tone, metrics))
        .child(label.into())
}

fn monitor_detail_line(text: String, metrics: Metrics) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .child(text)
}

fn monitor_title_line(text: String, metrics: Metrics) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(metrics.caption_size())
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(text)
}

const MONITOR_PROGRESS_BAR_HEIGHT: f32 = 6.0;

/// How a usage reads: high, elevated, or nothing to point out (R3, R7).
fn usage_tone(percent: f32) -> Tone {
    if percent >= MONITOR_HIGH_USAGE_PERCENT {
        Tone::Danger
    } else if percent >= MONITOR_WARNING_USAGE_PERCENT {
        Tone::Warning
    } else {
        Tone::Neutral
    }
}

/// The colour of a usage bar: `calm` until the usage is worth pointing out.
fn usage_fill(percent: f32, calm: gpui::Rgba) -> gpui::Rgba {
    match usage_tone(percent) {
        Tone::Danger => theme::swatch(palette::DANGER),
        Tone::Warning => theme::swatch(palette::WARNING),
        _ => calm,
    }
}

fn monitor_disconnected_card(ux: &MonitorUxStrings, metrics: Metrics) -> Div {
    components::banner(Tone::Warning, metrics)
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
    components::banner(tone, metrics)
        .py(metrics.space(spacing::NARROW))
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .debug_selector(|| "monitor.notice".to_owned())
        .child(text.to_owned())
}

fn monitor_empty_row(text: &'static str, metrics: Metrics) -> Div {
    div()
        .py(metrics.scale(spacing::BASE))
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_MUTED))
        .debug_selector(|| "monitor.empty".to_owned())
        .child(text)
}

/// A table without rows: why, and what helps where something does.
fn monitor_empty_table(words: &'static str, action: Option<AnyElement>, metrics: Metrics) -> Div {
    components::empty_state(Icon::Search, words, None, action, metrics)
        .debug_selector(|| "monitor.empty".to_owned())
}

const MONITOR_SPARKLINE_HEIGHT: f32 = 84.0;
const MONITOR_INLINE_SPARKLINE_HEIGHT: f32 = 60.0;
