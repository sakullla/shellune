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
    ContainerLiveStats, ContainerMountSummary, ContainerRuntimeDetails, CpuBreakdown, CpuCoreUsage,
    DiskIoRate, ExecError, MonitorModuleStatus, MonitorTimeWindow, NetworkPortEntry,
    POSIX_PROCESS_ACTIONS, ProcessAction, ProcessPlatform, ProcessTreeRow, ServiceAction,
    ServiceManagerKind, ServicePrivilege, ServiceState, SystemServiceEntry, TrendSeriesF32,
    TrendSeriesF64, compute_trend_stats_f32, compute_trend_stats_f64, is_sensitive_process,
    service_logs_args, service_logs_command,
};
use shellune_core::{SessionId, SessionKind, SessionState};
use shellune_ssh::Cancel;
use shellune_ssh::SharedSshTransport;
use shellune_ssh::monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerInfo, ContainerPrivilege,
    DEFAULT_MONITOR_TIMEOUT, DiskMountUsage, HostSystemInfo, MemoryUsage, MonitorError,
    NetInterfaceRate, ProcessEntry, ProcessSignal, SwapUsage, container_logs_command,
    container_shell_command, probe_container_runtime_details, probe_containers, probe_ports,
    probe_processes, probe_resources_extended, probe_services, remove_container_image,
    run_container_action, run_service_action, send_process_signal,
};
use shellune_terminal::sysmon::{
    probe_local_container_runtime_details, probe_local_services, run_local_service_action,
};
use shellune_terminal::{LocalContainerCli, LocalMonitor, probe_local_containers};

use super::{SessionSidePanel, ShelluneView};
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
    format_service_monitor_summary, format_uptime, ranked_disks, ranked_net_interfaces,
    visible_processes_from,
};
use crate::app::nav::Destination;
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

/// Minimum logical workspace width to show full CPU/MEM/NET telemetry pill in the bottom bar (R8).
const TELEMETRY_PILL_WIDE_MIN_WIDTH: f32 = 960.0;

/// Minimum logical workspace width to show compact CPU/MEM telemetry pill in the bottom bar (R8).
const TELEMETRY_PILL_MIN_WIDTH: f32 = 620.0;

/// Background resource sampling keepalive window after Monitor -> Ask AI in narrow mode (10 min, R10).
const MONITOR_AI_KEEPALIVE_MS: u64 = 10 * 60 * 1_000;

/// Maximum containers whose mount summaries are inspected per refresh cycle (R9).
const MAX_CONTAINER_MOUNT_INSPECT: usize = 32;

/// Reserved single-line footer height below interactive trend charts so hover tooltips never
/// shift the chart canvas vertically (R8).
const CHART_FOOTER_HEIGHT: f32 = 22.0;

/// Inner padding of interactive trend chart canvases (R8).
const CHART_PAD: f32 = 4.0;

/// Stroke width for interactive chart hover crosshair (R8).
const CHART_CROSSHAIR_STROKE: f32 = 1.0;

/// Stroke width for hovered sample dot highlight (R8).
const CHART_HOVER_DOT_STROKE: f32 = 4.5;

/// Half-width for hovered sample dot stroke (R8).
const CHART_HOVER_DOT_HALF: f32 = 1.5;

/// Per-depth horizontal indentation for Process Tree rows (R9).
const TREE_INDENT_STEP: f32 = 12.0;

/// Height of individual per-core CPU bars inside the CPU card (R9).
const PER_CORE_BAR_HEIGHT: f32 = 4.0;

/// Width of protocol pill in the Ports tab (R9).
const PORT_PROTO_WIDTH: f32 = 40.0;

/// Width below which the process table drops its secondary columns, so that the process
/// name keeps room beside the fixed ones (R3).
const MONITOR_NARROW_WIDTH: f32 = 460.0;

/// Minimum usable width of inline Monitor filter fields before wrapping onto their own line (R8).
const MONITOR_FILTER_MIN_WIDTH: f32 = 112.0;

/// Width from which the resource and container cards stand in two columns (R8).
const MONITOR_TWO_COLUMN_WIDTH: f32 = 760.0;

/// Width from which the process table also shows the command line, state and run time (R8).
const MONITOR_WIDE_TABLE_WIDTH: f32 = 860.0;

/// CPU, memory, swap or disk usage at or above which a value is flagged as elevated.
const MONITOR_WARNING_USAGE_PERCENT: f32 = 75.0;

/// CPU, memory, swap or disk usage at or above which a value is flagged as high (R3).
const MONITOR_HIGH_USAGE_PERCENT: f32 = 90.0;

/// Mount usage threshold at which secondary mounts are flagged on the disk card.
const MONITOR_OTHER_DISK_WARN_PERCENT: f32 = 85.0;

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
const COL_PCT_WIDTH: f32 = 60.0;
const COL_USER_WIDTH: f32 = 72.0;
const COL_RSS_WIDTH: f32 = 64.0;
const COL_STATE_WIDTH: f32 = 48.0;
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

    /// Whether the current terminal workspace width has enough room to render the
    /// bottom-bar live telemetry pill (avoiding wasted background probes when folded, R8).
    pub(super) fn monitor_telemetry_pill_fits(&self) -> bool {
        let available_w = f32::from(self.viewport_width - self.workbench_left_inline_width());
        let scale = f32::from(self.metrics().scale(MONITOR_SCALE_UNIT)).max(0.5);
        (available_w / scale) >= TELEMETRY_PILL_MIN_WIDTH
    }

    /// Whether the bottom-bar live telemetry pill is active for the current terminal session (R8).
    ///
    /// Shown only for SSH and local terminal tabs when Monitor is closed, the pill toggle
    /// is enabled, viewport width fits the pill, and no blocking tool modal / focus mode /
    /// fullscreen remote desktop is active.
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
        self.bar_session()
            .is_some_and(|id| self.monitor_source_kind(id).is_some())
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
                    state.ports_filter.clone(),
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
                    && state.ports_filter != text
                {
                    state.ports_filter = text;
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

    /// Renders the compact live telemetry pill inside the unified terminal bottom bar (R8).
    ///
    /// Shown for SSH and local sessions when Monitor is closed and the toggle is on;
    /// hides on Serial/Telnet/RDP/VNC and folds rates or hides cleanly on narrow widths.
    pub(super) fn monitor_telemetry_pill(
        &self,
        session_id: SessionId,
        logical_w: f32,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.monitor_telemetry_pill_active()
            || self.bar_session() != Some(session_id)
            || logical_w < TELEMETRY_PILL_MIN_WIDTH
        {
            return None;
        }
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = workbench_ux_for(locale);
        let snap = self
            .monitor
            .get(session_id)
            .and_then(|st| st.latest_resource.as_ref());
        let cpu = snap.and_then(|s| s.cpu_percent);
        let mem = snap.and_then(|s| s.memory.map(|m| m.usage_percent));
        let net = snap.and_then(|s| ranked_net_interfaces(&s.net).first().copied());
        let cpu_text = format_percent(cpu, "—");
        let mem_text = format_percent(mem, "—");
        let rx_text = format_rate(net.and_then(|n| n.rx_bytes_per_sec));
        let tx_text = format_rate(net.and_then(|n| n.tx_bytes_per_sec));
        let show_net = logical_w >= TELEMETRY_PILL_WIDE_MIN_WIDTH;

        let cpu_color = match cpu.map(usage_tone) {
            Some(Tone::Danger) => theme::swatch(palette::DANGER),
            Some(Tone::Warning) => theme::swatch(palette::WARNING),
            _ => theme::swatch(palette::TEXT_SECONDARY),
        };
        let mem_color = match mem.map(usage_tone) {
            Some(Tone::Danger) => theme::swatch(palette::DANGER),
            Some(Tone::Warning) => theme::swatch(palette::WARNING),
            _ => theme::swatch(palette::TEXT_SECONDARY),
        };
        let tip = format!(
            "{}\n{} {cpu_text} · {} {mem_text} · {} ↓{rx_text} ↑{tx_text}",
            wb.monitor_pill_tooltip, wb.monitor_pill_cpu, wb.monitor_pill_mem, wb.monitor_pill_net
        );

        let mut pill = div()
            .id("terminal.bar.telemetry_pill")
            .debug_selector(|| "terminal.bar.telemetry_pill".to_owned())
            .flex()
            .flex_none()
            .items_center()
            .h(metrics.hit_target())
            .px(metrics.scale(spacing::TIGHT))
            .gap(metrics.scale(spacing::TIGHT))
            .rounded(metrics.radius_small())
            .cursor_pointer()
            .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            .tooltip(components::tooltip(tip))
            .on_click(cx.listener(|view, _event, _window, cx| {
                view.open_monitor_panel(cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .child(
                        div()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child("CPU"),
                    )
                    .child(div().text_color(cpu_color).child(cpu_text)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .child(
                        div()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .child("MEM"),
                    )
                    .child(div().text_color(mem_color).child(mem_text)),
            );

        if show_net {
            pill = pill.child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "terminal.bar.telemetry_pill.net".to_owned())
                    .child(format!("↓{rx_text} ↑{tx_text}")),
            );
        }

        Some(pill)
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
        state.open_dropdown = None;
        if action.requires_confirmation() || sensitive {
            state.pending_confirm = Some(MonitorConfirm::Process {
                pid: process.pid,
                name: process.command.clone(),
                command: process.command_line.clone(),
                action,
                sensitive,
            });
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
        #[cfg(test)]
        {
            self.monitor.process_action_count = self.monitor.process_action_count.saturating_add(1);
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                let Some(state) = view.monitor.get_mut(session_id) else {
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
                view.monitor_finish_container_op(session_id, action_label, &target, outcome, cx);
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
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |view, cx| {
                let ux = monitor_ux_for(view.workspace.locale());
                view.monitor_finish_container_op(
                    session_id,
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
        action_label: &str,
        target: &str,
        outcome: Result<Result<(), MonitorError>, oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        let ux = monitor_ux_for(self.workspace.locale());
        let Some(state) = self.monitor.get_mut(session_id) else {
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
        let confirm = self
            .monitor
            .get_mut(session_id)
            .and_then(|state| state.pending_confirm.take());
        let Some(confirm) = confirm else {
            return;
        };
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
        #[cfg(test)]
        {
            self.monitor
                .service_action_log
                .push((manager, name.clone(), action, privilege));
            if let Some(result) = self.monitor.service_action_mock_result.clone() {
                let ux = monitor_ux_for(self.workspace.locale());
                let action_label = service_action_label(action, ux);
                self.monitor_finish_service_op(session_id, action_label, &name, Ok(result), cx);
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
                view.monitor_finish_service_op(session_id, action_label, &name, outcome, cx);
            });
        })
        .detach();
    }

    fn monitor_finish_service_op(
        &mut self,
        session_id: SessionId,
        action_label: &str,
        target: &str,
        outcome: Result<Result<(), MonitorError>, oneshot::Canceled>,
        cx: &mut Context<Self>,
    ) {
        let ux = monitor_ux_for(self.workspace.locale());
        let Some(state) = self.monitor.get_mut(session_id) else {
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
                - metrics.scale(components::ACTIVITY_RAIL_WIDTH)
                - metrics.scale(super::SESSION_SHEET_GUTTER) * 2.0
        } else if self.side_panel_dock_capable() {
            self.side_panel_width()
        } else {
            self.viewport_width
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
        } else if width >= metrics.scale(MONITOR_NARROW_WIDTH) {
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

    /// Up and Down move the selected process, and the find shortcut goes to the filter,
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
        if modifiers.number_of_modifiers() != 0
            || state.active_tab != MonitorTab::Processes
            || !matches!(key, "up" | "down")
        {
            return;
        }
        let (row, pid) = {
            let pids: Vec<u32> = match state.process_view_mode {
                ProcessViewMode::Table => {
                    let filtered = state.filtered_processes();
                    visible_processes_from(&filtered, state.selected_pid)
                        .into_iter()
                        .map(|p| p.pid)
                        .collect()
                }
                ProcessViewMode::Tree => state
                    .filtered_process_tree()
                    .into_iter()
                    .take(MAX_PROCESS_ROWS)
                    .map(|(row, _)| row.pid)
                    .collect(),
            };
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
        let metrics = self.metrics();
        let surface = self.monitor_surface(true, cx).overflow_hidden();
        div()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .debug_selector(|| "monitor.fullscreen".to_owned())
            .child(super::workspace_inset_sheet(
                surface,
                true,
                Some("monitor.fullscreen.sheet"),
                metrics,
            ))
    }

    /// The monitor itself, the same beside the terminal and in full screen (R8).
    fn monitor_surface(&mut self, fullscreen: bool, cx: &mut Context<Self>) -> Div {
        self.ensure_monitor_filter_fields(cx);
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);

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
                field.set_placeholder(ux.container_filter_placeholder, cx);
            });
        }
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            field.update(cx, |field, cx| {
                field.set_placeholder(wb.monitor_services_filter_placeholder, cx);
            });
        }

        let panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::swatch(palette::SURFACE))
            .when(fullscreen, |panel| panel.rounded(px(radius::XLARGE)))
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
                        .p(metrics.scale(spacing::SNUG))
                        .whitespace_normal()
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
        let stale = !connected || state.polling_stopped;
        let interval_open = state.open_dropdown == Some(MonitorDropdown::Interval);
        let pending_confirm = state.pending_confirm.clone();

        let header =
            self.monitor_panel_header(Some((session_id, kind)), connected, fullscreen, metrics, cx);
        let sub_bar = self.monitor_sub_tab_bar(
            session_id,
            &enabled_tabs,
            active_tab,
            paused,
            in_flight,
            connected,
            interval_secs,
            interval_open,
            metrics,
            cx,
        );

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

        let mut panel = panel.child(header).child(sub_bar);
        if interval_open {
            panel = panel.child(
                div()
                    .px(metrics.scale(spacing::SNUG))
                    .pt(metrics.scale(spacing::HAIRLINE))
                    .child(self.monitor_interval_menu(session_id, interval_secs, metrics, cx)),
            );
        }
        if let Some(confirm) = pending_confirm {
            panel =
                panel.child(self.monitor_confirm_bar(session_id, &confirm, connected, metrics, cx));
        }
        if !connected {
            // Outside the faded body: this is the way back, not old data.
            panel = panel.child(
                div()
                    .flex_none()
                    .px(metrics.scale(spacing::SNUG))
                    .pt(metrics.scale(spacing::SNUG))
                    .child(self.monitor_disconnected_card(session_id, metrics, cx)),
            );
        }
        panel.child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                // Data that is no longer refreshed stays readable but steps back (R3).
                .when(stale, |body| body.opacity(0.72))
                .child(body),
        )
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
        if !self.ai_enabled {
            return;
        }
        let target = self.monitor_target_label(session_id, kind);
        let Some((summary, captured_at_ms)) = self.monitor.get(session_id).and_then(|st| {
            let snap = st.latest_resource.as_ref()?;
            let top = st.filtered_processes();
            Some((
                format_host_monitor_summary(&target, snap, &top),
                Some(snap.captured_at_ms),
            ))
        }) else {
            return;
        };
        let prompt = monitor_ux_for(self.workspace.locale())
            .diagnose_host_prompt
            .to_owned();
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
            .and_then(|st| st.last_updated_ms);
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
            .and_then(|st| st.last_updated_ms);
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
            .and_then(|st| st.last_updated_ms);
        let focus = format!(
            "{} {}:{}",
            port.protocol.label(),
            port.local_address,
            port.local_port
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
            .and_then(|st| st.last_updated_ms);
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

    /// The panel's head: the row the AI and Notes panels have - what it is and what it
    /// watches, then Expand and Close, or the way back beside the terminal in full
    /// screen - and under it the refresh state and when it last updated (R3, R7, R8).
    fn monitor_panel_header(
        &self,
        target: Option<(SessionId, MonitorSourceKind)>,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let shared = copy::shared_for(locale);

        let mut title_row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .child(icons::icon(
                Icon::Monitor,
                metrics.small_icon_size(),
                theme::swatch(palette::ACCENT),
            ))
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.header.title".to_owned())
                    .child(ux.panel_title),
            );
        if let Some((session_id, kind)) = target {
            let label = self.monitor_target_label(session_id, kind);
            title_row = title_row.child(
                div()
                    .id("monitor.header.target")
                    .debug_selector(|| "monitor.header.target".to_owned())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(format!("{}: {label}", ux.target_label)))
                    .child(label),
            );
        }

        let diagnose = target
            .filter(|(session_id, _)| {
                self.ai_enabled
                    && self
                        .monitor
                        .get(*session_id)
                        .is_some_and(|st| st.latest_resource.is_some())
            })
            .map(|(session_id, kind)| {
                self.monitor_stop(
                    components::icon_only_button(Icon::Sparkle, metrics)
                        .flex_none()
                        .id("monitor.diagnose_ai"),
                )
                .debug_selector(|| "monitor.diagnose_ai".to_owned())
                .tooltip(components::tooltip(ux.diagnose_with_ai_hint))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.monitor_diagnose_host_with_ai(session_id, kind, cx);
                }))
                .into_any_element()
            });

        let head = if fullscreen {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .px(metrics.scale(spacing::SNUG))
                .py(metrics.scale(spacing::TIGHT))
                .border_b_1()
                .border_color(theme::swatch(palette::BORDER))
                .child(title_row)
                .children(diagnose)
                .child(
                    self.monitor_stop(
                        components::icon_only_button(Icon::SplitRight, metrics)
                            .flex_none()
                            .id("monitor.fullscreen.dock"),
                    )
                    .debug_selector(|| "monitor.fullscreen.dock".to_owned())
                    .tooltip(components::tooltip(shared.dock_side_panel))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.dock_fullscreen_to_side_panel(SessionSidePanel::Monitor, window, cx);
                    })),
                )
        } else {
            self.side_panel_header_row(
                SessionSidePanel::Monitor,
                title_row.into_any_element(),
                diagnose,
                cx,
            )
        };

        let mut header = div()
            .flex()
            .flex_col()
            .flex_none()
            .debug_selector(|| "monitor.header".to_owned())
            .child(head);

        if let Some((session_id, _)) = target
            && let Some(state) = self.monitor.get(session_id)
        {
            let (tone, status) = monitor_status(state, connected, ux);
            let updated = state.last_updated_ms.map_or_else(
                || ux.never_updated.to_owned(),
                |at| {
                    copy::fill(
                        ux.updated_ago,
                        &[("age", &format_age(now_unix_ms(), at, locale))],
                    )
                },
            );
            let stale = (!connected || state.polling_stopped) && state.last_updated_ms.is_some();
            let dot = match tone {
                Tone::Positive => palette::POSITIVE,
                Tone::Warning => palette::WARNING,
                Tone::Danger => palette::DANGER,
                _ => palette::TEXT_MUTED,
            };
            header = header.child(
                // What does not fit beside the status goes under it, whole (R7).
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .min_w_0()
                    .px(metrics.scale(spacing::SNUG))
                    .pt(metrics.scale(spacing::TIGHT))
                    .text_size(metrics.caption_size())
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(metrics.scale(spacing::TIGHT))
                            .mr(metrics.scale(spacing::TIGHT))
                            .child(
                                div()
                                    .flex_none()
                                    .size(metrics.scale(STATUS_DOT_SIZE))
                                    .rounded_full()
                                    .bg(theme::swatch(dot)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .debug_selector(|| "monitor.header.status".to_owned())
                                    .child(status),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .mr(metrics.scale(spacing::TIGHT))
                            .whitespace_nowrap()
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.header.updated".to_owned())
                            .child(updated),
                    )
                    .when(stale, |row| {
                        row.child(
                            components::tag(ux.stale_badge, metrics)
                                .ml_auto()
                                .debug_selector(|| "monitor.stale".to_owned()),
                        )
                    }),
            );
        }
        header
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_sub_tab_bar(
        &self,
        session_id: SessionId,
        enabled_tabs: &[MonitorTab],
        active_tab: MonitorTab,
        paused: bool,
        in_flight: bool,
        connected: bool,
        interval_secs: u16,
        interval_open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let mut tabs = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            // A margin and not a gap of the row: beside a gap the automatic margin of the
            // controls stops short of the row's end.
            .mr(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.tabs".to_owned());

        for &tab in enabled_tabs {
            let active = tab == active_tab;
            let label = match tab {
                MonitorTab::Resources => ux.tab_resources,
                MonitorTab::Processes => ux.tab_processes,
                MonitorTab::Ports => wb.monitor_tab_ports,
                MonitorTab::Containers => ux.tab_containers,
                MonitorTab::Services => wb.monitor_tab_services,
            };
            let sel = format!("monitor.tab.{}", tab.id());
            let mut btn = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .flex_none()
                .whitespace_nowrap()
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

        let pill_on = self.monitor_prefs.status_pill_enabled();
        let pill_btn = self
            .monitor_stop(
                components::toggle_icon_button(
                    if pill_on { Icon::Eye } else { Icon::EyeOff },
                    pill_on,
                    metrics,
                )
                .id("monitor.pill.toggle"),
            )
            .debug_selector(|| "monitor.pill.toggle".to_owned())
            .tooltip(components::tooltip(format!(
                "{}\n{}",
                wb.monitor_pill_toggle_label, wb.monitor_pill_toggle_hint
            )))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.set_monitor_status_pill_enabled(!pill_on, cx);
            }));

        let interval_text = copy::fill(
            ux.settings_interval_unit,
            &[("secs", &interval_secs.to_string())],
        );
        let interval = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.interval",
                interval_text,
                interval_open,
                metrics,
            ))
            .tooltip(components::tooltip(ux.settings_interval_label))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::Interval, cx);
            }));

        let pause_btn =
            components::icon_only_button(if paused { Icon::Play } else { Icon::Pause }, metrics)
                .id("monitor.pause")
                .debug_selector(|| "monitor.pause".to_owned())
                .tooltip(components::tooltip(if paused {
                    ux.resume
                } else {
                    ux.pause
                }))
                .when(!connected, |b| b.opacity(0.45).cursor_default())
                .when(connected, |b| {
                    self.monitor_stop(b)
                        .on_click(cx.listener(|view, _, _, cx| view.monitor_toggle_pause(cx)))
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
                self.monitor_stop(b)
                    .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx)))
            });

        // The tabs keep their whole names; where both do not fit in one row the controls
        // go to a second one (R7).
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::HAIRLINE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "monitor.tab_row".to_owned())
            .child(tabs)
            .child(
                div()
                    .debug_selector(|| "monitor.tab_controls".to_owned())
                    .flex()
                    .flex_none()
                    .ml_auto()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(pill_btn)
                    .child(interval)
                    .child(pause_btn)
                    .child(refresh_btn),
            )
    }

    fn monitor_interval_menu(
        &self,
        session_id: SessionId,
        current: u16,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let items = MONITOR_INTERVAL_PRESETS
            .iter()
            .map(|&secs| {
                let label = copy::fill(ux.settings_interval_unit, &[("secs", &secs.to_string())]);
                let selector = format!("monitor.interval.option.{secs}");
                let on_pick: MenuPick = Box::new(move |view, cx| {
                    if let Some(state) = view.monitor.get_mut(session_id) {
                        state.open_dropdown = None;
                    }
                    view.set_monitor_interval_secs(secs, cx);
                });
                (label, selector, secs == current, on_pick)
            })
            .collect();
        self.monitor_dropdown_menu("monitor.interval.menu", items, metrics, cx)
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
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.confirm.title".to_owned())
                    .child(title),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(body),
            )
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
            )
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
            actions = actions.child(
                self.monitor_stop(
                    components::compact_button(ux.retry, Variant::Secondary, metrics)
                        .id("monitor.retry"),
                )
                .debug_selector(|| "monitor.retry".to_owned())
                .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx))),
            );
            if offer_sudo {
                actions = actions.child(
                    self.monitor_stop(
                        components::compact_button(ux.privilege_sudo, Variant::Secondary, metrics)
                            .id("monitor.containers.switch_sudo"),
                    )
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

        let stopped = state.polling_stopped;
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(if stopped {
                palette::DANGER
            } else {
                palette::WARNING
            }))
            .bg(theme::swatch(if stopped {
                palette::DANGER_TINT
            } else {
                palette::WARNING_TINT
            }))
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
    // Resources Tab (R1)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn monitor_resources_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let state = self.monitor.get(session_id);
        let two_columns = self.monitor_two_columns(metrics);

        let mut content = div()
            .id("monitor.resources.scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .when_some(state, |content, state| {
                content.track_scroll(state.resources_scroll.handle(fullscreen))
            })
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.resources".to_owned());

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            content = content.child(problem);
        }

        let Some(st) = state else {
            return content.child(monitor_placeholders(3, metrics));
        };
        let Some(snap) = st.latest_resource.as_ref() else {
            if connected && st.last_error.is_none() {
                content = content.child(monitor_placeholders(3, metrics));
            }
            return content;
        };

        let trends = st.sampler.history().len() >= 2;
        let height = if two_columns {
            MONITOR_SPARKLINE_HEIGHT
        } else {
            MONITOR_INLINE_SPARKLINE_HEIGHT
        };
        let time_window = st.time_window;
        let chart_hover = st.chart_hover;

        content = content.child(self.monitor_time_window_bar(session_id, time_window, metrics, cx));

        let mut cards = vec![
            self.monitor_cpu_card(
                session_id,
                snap.cpu_percent,
                st.cpu_is_warming(),
                snap.cpu_breakdown,
                snap.host.cpu_cores,
                &st.latest_cpu_cores,
                st.cpu_cores_expanded,
                two_columns,
                trends.then(|| st.cpu_series()),
                chart_hover,
                height,
                ux,
                metrics,
                cx,
            )
            .debug_selector(|| "monitor.card.cpu".to_owned()),
            self.monitor_memory_card(
                session_id,
                snap.memory,
                snap.swap,
                trends.then(|| st.memory_series()),
                chart_hover,
                height,
                ux,
                metrics,
                cx,
            )
            .debug_selector(|| "monitor.card.memory".to_owned()),
            self.monitor_disk_card(
                session_id,
                kind,
                &snap.disks,
                st.selected_disk_mount.as_deref(),
                st.open_dropdown == Some(MonitorDropdown::DiskMount),
                trends.then(|| st.selected_disk_series()),
                chart_hover,
                height,
                ux,
                metrics,
                cx,
            )
            .debug_selector(|| "monitor.card.disk".to_owned()),
            self.monitor_net_card(
                session_id,
                &snap.net,
                st.selected_net_iface.as_deref(),
                st.open_dropdown == Some(MonitorDropdown::NetIface),
                trends.then(|| st.selected_net_series()),
                chart_hover,
                height,
                ux,
                metrics,
                cx,
            )
            .debug_selector(|| "monitor.card.network".to_owned()),
        ];

        if !matches!(st.latest_disk_io, MonitorModuleStatus::NotProbed) {
            cards.push(
                self.monitor_disk_io_card(
                    session_id,
                    &st.latest_disk_io,
                    st.selected_disk_io_device.as_deref(),
                    st.open_dropdown == Some(MonitorDropdown::DiskIoDevice),
                    trends.then(|| st.selected_disk_io_series()),
                    chart_hover,
                    height,
                    ux,
                    metrics,
                    cx,
                )
                .debug_selector(|| "monitor.card.disk_io".to_owned()),
            );
        }

        let load_not_applicable =
            kind == MonitorSourceKind::Local && !ProcessPlatform::current().has_load_average();
        content
            .children(monitor_card_rows(cards, two_columns, metrics))
            .child(self.monitor_host_section(
                session_id,
                &snap.host,
                st.host_expanded,
                load_not_applicable,
                metrics,
                cx,
            ))
    }

    /// Selectable `1m / 5m / 15m` history time-window switcher for interactive resource charts (R8).
    fn monitor_time_window_bar(
        &self,
        session_id: SessionId,
        active: MonitorTimeWindow,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.window.bar".to_owned());
        for window_opt in MonitorTimeWindow::ALL {
            let label = match window_opt {
                MonitorTimeWindow::OneMinute => wb.monitor_window_1m,
                MonitorTimeWindow::FiveMinutes => wb.monitor_window_5m,
                MonitorTimeWindow::FifteenMinutes => wb.monitor_window_15m,
            };
            let selected = window_opt == active;
            let sel = format!("monitor.window.{}", window_opt.label());
            let mut chip = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .child(label);
            if selected {
                chip = chip
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                chip = chip
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        if st.time_window != window_opt {
                            st.time_window = window_opt;
                            st.chart_hover = None;
                            cx.notify();
                        }
                    }));
            }
            bar = bar.child(chip);
        }
        bar
    }

    /// CPU resource card with interactive percentage chart and expandable per-core bars (R8, R9).
    #[allow(clippy::too_many_arguments)]
    fn monitor_cpu_card(
        &self,
        session_id: SessionId,
        cpu_percent: Option<f32>,
        warming: bool,
        cpu_breakdown: Option<CpuBreakdown>,
        cpu_cores: Option<u32>,
        per_core: &MonitorModuleStatus<Vec<CpuCoreUsage>>,
        cores_expanded: bool,
        two_columns: bool,
        series: Option<TrendSeriesF32>,
        chart_hover: Option<(MonitorChartKind, usize)>,
        trend_height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = monitor_card(metrics);
        let title = match cpu_cores {
            Some(cores) => format!(
                "{} · {}",
                ux.cpu_label,
                copy::fill(ux.cores_unit, &[("count", &cores.to_string())])
            ),
            None => ux.cpu_label.to_owned(),
        };
        card = match cpu_percent {
            Some(pct) => card
                .child(monitor_usage_header(&title, Some(pct), ux, metrics))
                .child(monitor_progress_bar(
                    pct,
                    theme::swatch(palette::ACCENT),
                    metrics,
                )),
            None => card.child(monitor_card_header(
                &title,
                if warming {
                    ux.cpu_warming
                } else {
                    ux.metric_unavailable
                }
                .to_owned(),
                metrics,
            )),
        };
        if let Some(breakdown) = cpu_breakdown {
            card = card.child(monitor_detail_line(
                copy::fill(
                    ux.cpu_breakdown,
                    &[
                        ("user", &format!("{:.1}%", breakdown.user_percent)),
                        ("sys", &format!("{:.1}%", breakdown.system_percent)),
                        ("iowait", &format!("{:.1}%", breakdown.iowait_percent)),
                    ],
                ),
                metrics,
            ));
        }
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Cpu,
                series,
                theme::swatch(palette::ACCENT),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        if !matches!(per_core, MonitorModuleStatus::NotProbed) {
            let toggle_label = if cores_expanded {
                wb.monitor_per_core_collapse
            } else {
                wb.monitor_per_core_expand
            };
            card = card.child(
                self.monitor_stop(
                    components::disclosure(cores_expanded, toggle_label, String::new(), metrics)
                        .id("monitor.cpu.cores.toggle"),
                )
                .debug_selector(|| "monitor.cpu.cores.toggle".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.cpu_cores_expanded = !st.cpu_cores_expanded;
                    cx.notify();
                })),
            );
            if cores_expanded {
                match per_core {
                    MonitorModuleStatus::Available(cores) if !cores.is_empty() => {
                        let cols = if two_columns { 4 } else { 2 };
                        let mut grid = div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .debug_selector(|| "monitor.cpu.cores.grid".to_owned());
                        for chunk in cores.chunks(cols) {
                            let mut row = div()
                                .flex()
                                .w_full()
                                .min_w_0()
                                .gap(metrics.scale(spacing::TIGHT));
                            for core in chunk {
                                let core_idx = core.core_index;
                                let pct_text =
                                    format_percent(core.usage_percent, ux.metric_unavailable);
                                let pct = core.usage_percent.unwrap_or(0.0).clamp(0.0, 100.0);
                                row = row.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(metrics.scale(spacing::HAIRLINE))
                                        .debug_selector(move || {
                                            format!("monitor.cpu.core.{core_idx}")
                                        })
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .text_size(metrics.caption_size())
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(theme::swatch(
                                                            palette::TEXT_MUTED,
                                                        ))
                                                        .child(core.label.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(theme::swatch(
                                                            palette::TEXT_PRIMARY,
                                                        ))
                                                        .child(pct_text),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(metrics.scale(PER_CORE_BAR_HEIGHT))
                                                .rounded(px(radius::SMALL))
                                                .bg(theme::swatch(palette::SURFACE_HOVER))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(gpui::relative(pct / 100.0))
                                                        .bg(usage_fill(
                                                            pct,
                                                            theme::swatch(palette::ACCENT),
                                                        )),
                                                ),
                                        ),
                                );
                            }
                            grid = grid.child(row);
                        }
                        card = card.child(grid);
                    }
                    MonitorModuleStatus::Unavailable { reason }
                    | MonitorModuleStatus::Error { detail: reason } => {
                        card = card.child(
                            div()
                                .whitespace_normal()
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "monitor.cpu.cores.unavailable".to_owned())
                                .child(reason.clone()),
                        );
                    }
                    _ => {}
                }
            }
        }
        card
    }

    /// Memory & swap resource card with interactive percentage chart (R8).
    #[allow(clippy::too_many_arguments)]
    fn monitor_memory_card(
        &self,
        session_id: SessionId,
        memory: Option<MemoryUsage>,
        swap: Option<SwapUsage>,
        series: Option<TrendSeriesF32>,
        chart_hover: Option<(MonitorChartKind, usize)>,
        trend_height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = monitor_card(metrics).child(monitor_usage_header(
            ux.memory_label,
            memory.map(|m| m.usage_percent),
            ux,
            metrics,
        ));
        if let Some(m) = memory {
            let mut detail = format!(
                "{} / {} · {}",
                format_bytes(m.used_bytes),
                format_bytes(m.total_bytes),
                copy::fill(
                    ux.memory_available,
                    &[("avail", &format_bytes(m.available_bytes))],
                )
            );
            if let Some(cached) = m.cached_bytes {
                detail.push_str(" · ");
                detail.push_str(&copy::fill(
                    ux.memory_cached,
                    &[("cache", &format_bytes(cached))],
                ));
            }
            card = card.child(monitor_memory_progress_bar(m, metrics)).child(
                div()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "monitor.memory.detail".to_owned())
                    .child(detail),
            );
        }
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Memory,
                series,
                theme::swatch(palette::POSITIVE),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        if let Some(s) = swap {
            card = card
                .child(
                    div()
                        .mt(metrics.scale(spacing::HAIRLINE))
                        .child(monitor_usage_header(
                            ux.swap_label,
                            Some(s.usage_percent),
                            ux,
                            metrics,
                        )),
                )
                .child(monitor_progress_bar(
                    s.usage_percent,
                    theme::swatch(palette::ACCENT),
                    metrics,
                ))
                .child(monitor_detail_line(
                    format!(
                        "{} / {}",
                        format_bytes(s.used_bytes),
                        format_bytes(s.total_bytes)
                    ),
                    metrics,
                ));
        }
        card
    }

    /// The host's facts, folded until asked for: they rarely change and are not what a
    /// look at the monitor is for (R7).
    fn monitor_host_section(
        &self,
        session_id: SessionId,
        host: &HostSystemInfo,
        expanded: bool,
        load_not_applicable: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let hint = host
            .hostname
            .clone()
            .unwrap_or_else(|| ux.metric_unavailable.to_owned());
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.host".to_owned())
            .child(
                self.monitor_stop(
                    components::disclosure(expanded, ux.host_info, hint, metrics)
                        .id("monitor.host.toggle"),
                )
                .debug_selector(|| "monitor.host.toggle".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                    st.host_expanded = !st.host_expanded;
                    cx.notify();
                })),
            )
            .when(expanded, |section| {
                section.child(monitor_host_card(
                    host,
                    load_not_applicable,
                    locale,
                    ux,
                    metrics,
                ))
            })
    }

    /// One dropdown for the mount point: system volumes left out, `/` first, long paths
    /// truncated with the full path in a tooltip (R2, R3).
    fn monitor_disk_selector(
        &self,
        session_id: SessionId,
        disks: &[DiskMountUsage],
        selected: Option<&str>,
        open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let ranked = ranked_disks(disks);
        let current = selected
            .map(str::to_owned)
            .or_else(|| ranked.first().map(|d| d.mount_point.clone()))
            .unwrap_or_default();
        let trigger = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.disk.picker",
                current.clone(),
                open,
                metrics,
            ))
            .tooltip(components::tooltip(format!(
                "{}: {current}",
                ux.disk_picker
            )))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::DiskMount, cx);
            }));
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(trigger);
        if open {
            let items = ranked
                .iter()
                .enumerate()
                .map(|(idx, disk)| {
                    let mount = disk.mount_point.clone();
                    let label = format!(
                        "{} · {}",
                        disk.mount_point,
                        format_percent(Some(disk.usage_percent), ux.metric_unavailable)
                    );
                    let on_pick: MenuPick = Box::new(move |view, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_disk_mount = Some(mount.clone());
                        st.open_dropdown = None;
                        cx.notify();
                    });
                    (
                        label,
                        format!("monitor.disk.mount.{idx}"),
                        Some(disk.mount_point.as_str()) == selected,
                        on_pick,
                    )
                })
                .collect();
            column =
                column.child(self.monitor_dropdown_menu("monitor.disk.menu", items, metrics, cx));
        }
        column
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_disk_card(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        disks: &[DiskMountUsage],
        selected: Option<&str>,
        open: bool,
        series: Option<TrendSeriesF32>,
        chart_hover: Option<(MonitorChartKind, usize)>,
        trend_height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = monitor_card(metrics);
        let ranked = ranked_disks(disks);
        let active = selected
            .and_then(|m| disks.iter().find(|d| d.mount_point == m))
            .or_else(|| ranked.first().copied());
        let value = active.map(|d| d.usage_percent);
        card = card.child(monitor_usage_header(ux.disk_label, value, ux, metrics));
        if disks.is_empty() {
            return card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.no_disks),
            );
        }
        if let Some(d) = active {
            card = card
                .child(monitor_progress_bar(
                    d.usage_percent,
                    theme::swatch(palette::ACCENT),
                    metrics,
                ))
                .child(monitor_detail_line(
                    format!(
                        "{} / {}",
                        format_bytes(d.used_bytes),
                        format_bytes(d.total_bytes)
                    ),
                    metrics,
                ));
        }
        if let Some(series) = series {
            card = card.children(self.monitor_interactive_percent_chart(
                session_id,
                MonitorChartKind::Disk,
                series,
                theme::swatch(palette::ACCENT),
                chart_hover,
                trend_height,
                ux,
                metrics,
                cx,
            ));
        }
        if ranked.len() > 1 {
            let other_high = ranked
                .iter()
                .filter(|d| {
                    active.is_none_or(|cur| cur.mount_point != d.mount_point)
                        && d.usage_percent >= MONITOR_OTHER_DISK_WARN_PERCENT
                })
                .count();
            if other_high > 0 {
                card = card.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::WARNING))
                        .debug_selector(|| "monitor.disk.other_high".to_owned())
                        .child(copy::fill(
                            ux.disk_other_high,
                            &[("count", &other_high.to_string())],
                        )),
                );
            }
            card = card
                .child(self.monitor_disk_selector(session_id, disks, selected, open, metrics, cx));
        } else if let Some(d) = active {
            card = card.child(monitor_detail_line(d.mount_point.clone(), metrics));
        }
        if kind == MonitorSourceKind::Ssh
            && self.allows(session_id, shellune_core::Capability::Files)
            && self.files.can_browse(session_id)
            && let Some(d) = active
        {
            let mount = d.mount_point.clone();
            card = card.child(
                div().flex().items_center().justify_end().child(
                    self.monitor_stop(
                        components::icon_label_button_sized(
                            Icon::FolderOpen,
                            wb.monitor_open_in_sftp,
                            Variant::Secondary,
                            components::ButtonSize::Compact,
                            metrics,
                        )
                        .id("monitor.disk.open_sftp"),
                    )
                    .debug_selector(|| "monitor.disk.open_sftp".to_owned())
                    .tooltip(components::tooltip(format!(
                        "{}: {mount}",
                        wb.monitor_open_in_sftp
                    )))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.open_files_at_remote_path(session_id, &mount, cx);
                    })),
                ),
            );
        }
        card
    }

    /// Block-device Disk I/O throughput card with device picker, interactive Read/Write chart,
    /// and isolated degraded state when OS counters are unavailable (R8, R9).
    #[allow(clippy::too_many_arguments)]
    fn monitor_disk_io_card(
        &self,
        session_id: SessionId,
        disk_io: &MonitorModuleStatus<Vec<DiskIoRate>>,
        selected: Option<&str>,
        open: bool,
        series: Option<(TrendSeriesF64, TrendSeriesF64)>,
        chart_hover: Option<(MonitorChartKind, usize)>,
        trend_height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let wb = workbench_ux_for(self.workspace.locale());
        let mut card = monitor_card(metrics);
        match disk_io {
            MonitorModuleStatus::Available(rates) if !rates.is_empty() => {
                let active = selected
                    .and_then(|dev| rates.iter().find(|r| r.device == dev))
                    .or_else(|| rates.iter().find(|r| r.active))
                    .or_else(|| rates.first());
                let header_value = active
                    .and_then(|r| r.busy_percent)
                    .map(|busy| format!("{busy:.0}%"))
                    .unwrap_or_default();
                card = card.child(monitor_card_header(
                    wb.monitor_disk_io_label,
                    header_value,
                    metrics,
                ));
                if let Some(rate) = active {
                    card = card
                        .child(monitor_legend_kv_row(
                            wb.monitor_disk_io_read,
                            rate_text(rate.read_bytes_per_sec, ux.metric_unavailable),
                            theme::swatch(palette::ACCENT),
                            metrics,
                        ))
                        .child(monitor_legend_kv_row(
                            wb.monitor_disk_io_write,
                            rate_text(rate.write_bytes_per_sec, ux.metric_unavailable),
                            theme::swatch(palette::POSITIVE),
                            metrics,
                        ));
                    if let Some((read_series, write_series)) = series {
                        card = card.children(self.monitor_interactive_rate_chart(
                            session_id,
                            MonitorChartKind::DiskIo,
                            (
                                wb.monitor_disk_io_read,
                                read_series,
                                theme::swatch(palette::ACCENT),
                            ),
                            (
                                wb.monitor_disk_io_write,
                                write_series,
                                theme::swatch(palette::POSITIVE),
                            ),
                            chart_hover,
                            trend_height,
                            ux,
                            metrics,
                            cx,
                        ));
                    }
                    card = card.child(monitor_detail_line(
                        format!(
                            "{}: {} {} · {} {}",
                            ux.net_total,
                            wb.monitor_disk_io_read,
                            format_bytes(rate.read_bytes_total),
                            wb.monitor_disk_io_write,
                            format_bytes(rate.write_bytes_total)
                        ),
                        metrics,
                    ));
                }
                if rates.len() > 1 {
                    let current = active.map(|r| r.device.clone()).unwrap_or_default();
                    let trigger = self
                        .monitor_stop(monitor_dropdown_trigger(
                            "monitor.disk_io.picker",
                            current.clone(),
                            open,
                            metrics,
                        ))
                        .tooltip(components::tooltip(format!(
                            "{}: {current}",
                            wb.monitor_disk_io_label
                        )))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_toggle_dropdown(
                                session_id,
                                MonitorDropdown::DiskIoDevice,
                                cx,
                            );
                        }));
                    card = card.child(trigger);
                    if open {
                        let items = rates
                            .iter()
                            .enumerate()
                            .map(|(idx, rate)| {
                                let dev = rate.device.clone();
                                let on_pick: MenuPick = Box::new(move |view, cx| {
                                    let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                    st.selected_disk_io_device = Some(dev.clone());
                                    st.open_dropdown = None;
                                    cx.notify();
                                });
                                (
                                    rate.device.clone(),
                                    format!("monitor.disk_io.device.{idx}"),
                                    Some(rate.device.as_str()) == selected,
                                    on_pick,
                                )
                            })
                            .collect();
                        card = card.child(self.monitor_dropdown_menu(
                            "monitor.disk_io.menu",
                            items,
                            metrics,
                            cx,
                        ));
                    }
                } else if let Some(rate) = active {
                    card = card.child(monitor_detail_line(rate.device.clone(), metrics));
                }
            }
            MonitorModuleStatus::Unavailable { reason }
            | MonitorModuleStatus::Error { detail: reason } => {
                card = card
                    .child(monitor_card_header(
                        wb.monitor_disk_io_label,
                        ux.metric_unavailable.to_owned(),
                        metrics,
                    ))
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.disk_io.unavailable".to_owned())
                            .child(reason.clone()),
                    );
            }
            _ => {
                card = card.child(monitor_card_header(
                    wb.monitor_disk_io_label,
                    ux.metric_unavailable.to_owned(),
                    metrics,
                ));
            }
        }
        card
    }

    fn monitor_net_selector(
        &self,
        session_id: SessionId,
        ifaces: &[NetInterfaceRate],
        selected: Option<&str>,
        open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let ranked = ranked_net_interfaces(ifaces);
        let current = selected
            .map(str::to_owned)
            .or_else(|| ranked.first().map(|n| n.name.clone()))
            .unwrap_or_default();
        let trigger = self
            .monitor_stop(monitor_dropdown_trigger(
                "monitor.net.picker",
                current.clone(),
                open,
                metrics,
            ))
            .tooltip(components::tooltip(format!("{}: {current}", ux.net_picker)))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.monitor_toggle_dropdown(session_id, MonitorDropdown::NetIface, cx);
            }));
        let mut column = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(trigger);
        if open {
            let items = ranked
                .iter()
                .enumerate()
                .map(|(idx, iface)| {
                    let name = iface.name.clone();
                    let on_pick: MenuPick = Box::new(move |view, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.selected_net_iface = Some(name.clone());
                        st.open_dropdown = None;
                        cx.notify();
                    });
                    (
                        iface.name.clone(),
                        format!("monitor.net.iface.{idx}"),
                        Some(iface.name.as_str()) == selected,
                        on_pick,
                    )
                })
                .collect();
            column =
                column.child(self.monitor_dropdown_menu("monitor.net.menu", items, metrics, cx));
        }
        column
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_net_card(
        &self,
        session_id: SessionId,
        ifaces: &[NetInterfaceRate],
        selected: Option<&str>,
        open: bool,
        series: Option<(TrendSeriesF64, TrendSeriesF64)>,
        chart_hover: Option<(MonitorChartKind, usize)>,
        trend_height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = monitor_card(metrics);
        let ranked = ranked_net_interfaces(ifaces);
        let active = selected
            .and_then(|n| ifaces.iter().find(|i| i.name == n))
            .or_else(|| ranked.first().copied());
        card = card.child(monitor_card_header(
            ux.network_label,
            String::new(),
            metrics,
        ));
        if ifaces.is_empty() {
            return card.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(ux.no_interfaces),
            );
        }
        if let Some(net) = active {
            card = card
                .child(monitor_legend_kv_row(
                    ux.net_rx,
                    rate_text(net.rx_bytes_per_sec, ux.metric_unavailable),
                    theme::swatch(palette::ACCENT),
                    metrics,
                ))
                .child(monitor_legend_kv_row(
                    ux.net_tx,
                    rate_text(net.tx_bytes_per_sec, ux.metric_unavailable),
                    theme::swatch(palette::POSITIVE),
                    metrics,
                ));
            if let Some((rx, tx)) = series {
                card = card.children(self.monitor_interactive_rate_chart(
                    session_id,
                    MonitorChartKind::Network,
                    (ux.net_rx, rx, theme::swatch(palette::ACCENT)),
                    (ux.net_tx, tx, theme::swatch(palette::POSITIVE)),
                    chart_hover,
                    trend_height,
                    ux,
                    metrics,
                    cx,
                ));
            }
            card = card.child(monitor_detail_line(
                format!(
                    "{}: {} {} · {} {}",
                    ux.net_total,
                    ux.net_rx,
                    format_bytes(net.rx_bytes_total),
                    ux.net_tx,
                    format_bytes(net.tx_bytes_total)
                ),
                metrics,
            ));
        }
        card.child(self.monitor_net_selector(session_id, ifaces, selected, open, metrics, cx))
    }

    /// Interactive `0..=100%` chart with Y-axis scale labels, `Now / Peak / Avg` summary,
    /// `None` gap breaks, and mouse-hover crosshair + timestamp/value tooltip (R8).
    #[allow(clippy::too_many_arguments)]
    fn monitor_interactive_percent_chart(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        series: TrendSeriesF32,
        color: gpui::Rgba,
        chart_hover: Option<(MonitorChartKind, usize)>,
        height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !series.iter().any(|(_, v)| v.is_some()) {
            return None;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        let stats = compute_trend_stats_f32(&series);
        let hovered_idx = chart_hover
            .filter(|(k, _)| *k == kind)
            .map(|(_, idx)| idx.min(series.len().saturating_sub(1)));
        let tooltip_line = hovered_idx.and_then(|idx| {
            let (ts_ms, val) = series.get(idx)?;
            let clock = format_sample_clock(*ts_ms);
            let time_text = copy::fill(wb.monitor_hover_time, &[("time", &clock)]);
            let val_text = format_percent(*val, ux.metric_unavailable);
            Some(format!("{time_text} · {val_text}"))
        });
        let normalized: Vec<Option<f32>> = series
            .iter()
            .map(|(_, v)| v.map(|p| (p / 100.0).clamp(0.0, 1.0)))
            .collect();
        let stats_line = format!(
            "{} {} · {} {} · {} {}",
            wb.monitor_stat_now,
            format_percent(stats.latest, ux.metric_unavailable),
            wb.monitor_stat_peak,
            format_percent(stats.peak, ux.metric_unavailable),
            wb.monitor_stat_avg,
            format_percent(stats.average, ux.metric_unavailable),
        );
        Some(self.monitor_interactive_chart_frame(
            session_id,
            kind,
            vec![(normalized, color)],
            ("100%".to_owned(), "50%".to_owned(), "0%".to_owned()),
            hovered_idx,
            tooltip_line,
            stats_line,
            height,
            metrics,
            cx,
        ))
    }

    /// Interactive dual-series byte-rate chart with Y-axis unit scale, `Now / Peak / Avg`
    /// summary, `None` gap breaks, and mouse-hover crosshair + tooltip (R8).
    #[allow(clippy::too_many_arguments)]
    fn monitor_interactive_rate_chart(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        primary: (&str, TrendSeriesF64, gpui::Rgba),
        secondary: (&str, TrendSeriesF64, gpui::Rgba),
        chart_hover: Option<(MonitorChartKind, usize)>,
        height: f32,
        ux: &MonitorUxStrings,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (label_a, series_a, color_a) = primary;
        let (label_b, series_b, color_b) = secondary;
        let has_data = series_a
            .iter()
            .chain(series_b.iter())
            .any(|(_, v)| v.is_some());
        if !has_data {
            return None;
        }
        let wb = workbench_ux_for(self.workspace.locale());
        let max_rate = series_a
            .iter()
            .chain(series_b.iter())
            .filter_map(|(_, v)| *v)
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(1024.0_f64, f64::max);
        let len = series_a.len().max(series_b.len());
        let hovered_idx = chart_hover
            .filter(|(k, _)| *k == kind)
            .map(|(_, idx)| idx.min(len.saturating_sub(1)));
        let tooltip_line = hovered_idx.and_then(|idx| {
            let ts_ms = series_a
                .get(idx)
                .or_else(|| series_b.get(idx))
                .map(|(ts, _)| *ts)?;
            let val_a = series_a.get(idx).and_then(|(_, v)| *v);
            let val_b = series_b.get(idx).and_then(|(_, v)| *v);
            let clock = format_sample_clock(ts_ms);
            let time_text = copy::fill(wb.monitor_hover_time, &[("time", &clock)]);
            Some(format!(
                "{time_text} · {label_a} {} · {label_b} {}",
                rate_text(val_a, ux.metric_unavailable),
                rate_text(val_b, ux.metric_unavailable),
            ))
        });
        let stats_a = compute_trend_stats_f64(&series_a);
        let stats_b = compute_trend_stats_f64(&series_b);
        let peak_both = match (stats_a.peak, stats_b.peak) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let avg_a = rate_text(stats_a.average, ux.metric_unavailable);
        let avg_b = rate_text(stats_b.average, ux.metric_unavailable);
        let stats_line = format!(
            "{} {}/{} · {} {} · {} {}/{}",
            wb.monitor_stat_now,
            rate_text(stats_a.latest, ux.metric_unavailable),
            rate_text(stats_b.latest, ux.metric_unavailable),
            wb.monitor_stat_peak,
            rate_text(peak_both, ux.metric_unavailable),
            wb.monitor_stat_avg,
            avg_a,
            avg_b,
        );
        let norm_a: Vec<Option<f32>> = series_a
            .iter()
            .map(|(_, v)| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
            .collect();
        let norm_b: Vec<Option<f32>> = series_b
            .iter()
            .map(|(_, v)| v.map(|r| (r / max_rate).clamp(0.0, 1.0) as f32))
            .collect();
        let y_top = format_rate(Some(max_rate));
        let y_mid = format_rate(Some(max_rate * 0.5));
        let y_bot = format_rate(Some(0.0));
        Some(self.monitor_interactive_chart_frame(
            session_id,
            kind,
            vec![(norm_a, color_a), (norm_b, color_b)],
            (y_top, y_mid, y_bot),
            hovered_idx,
            tooltip_line,
            stats_line,
            height,
            metrics,
            cx,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_interactive_chart_frame(
        &self,
        session_id: SessionId,
        kind: MonitorChartKind,
        series: Vec<(Vec<Option<f32>>, gpui::Rgba)>,
        yaxis: (String, String, String),
        hovered_idx: Option<usize>,
        tooltip_line: Option<String>,
        stats_line: String,
        height: f32,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind_id = kind.id();
        let grid_color = theme::faded(theme::swatch(palette::BORDER), 0.7);
        let crosshair_color = theme::faded(theme::swatch(palette::TEXT_SECONDARY), 0.75);
        let point_count = series.iter().map(|(pts, _)| pts.len()).max().unwrap_or(0);
        let view_weak = cx.entity().downgrade();

        let plot = div()
            .flex_1()
            .min_w_0()
            .h(metrics.scale(height))
            .rounded(px(radius::SMALL))
            .bg(theme::swatch(palette::SURFACE))
            .debug_selector(move || format!("monitor.chart.{kind_id}.canvas"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if w <= 4.0 || h <= 4.0 {
                            return;
                        }
                        let pad = CHART_PAD;
                        let inner_w = (w - pad * 2.0).max(1.0);
                        let inner_h = (h - pad * 2.0).max(1.0);
                        let baseline_y = bounds.origin.y + px(pad + inner_h);

                        // Top and midpoint reference rules.
                        for frac in [0.0_f32, 0.5_f32] {
                            let y = bounds.origin.y + px(pad + inner_h * frac);
                            let mut grid = PathBuilder::stroke(px(MONITOR_SPARKLINE_GRID_STROKE));
                            grid.move_to(point(bounds.origin.x + px(pad), y));
                            grid.line_to(point(bounds.origin.x + px(w - pad), y));
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, grid_color);
                            }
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
                            let area_color = theme::faded(*color, 0.14);
                            let mut segment: Vec<gpui::Point<Pixels>> = Vec::new();
                            let flush =
                                |segment: &mut Vec<gpui::Point<Pixels>>, window: &mut Window| {
                                    if segment.len() >= 2 {
                                        let mut area = PathBuilder::fill();
                                        area.move_to(point(segment[0].x, baseline_y));
                                        for pt in segment.iter() {
                                            area.line_to(*pt);
                                        }
                                        if let Some(last) = segment.last() {
                                            area.line_to(point(last.x, baseline_y));
                                        }
                                        area.close();
                                        if let Ok(path) = area.build() {
                                            window.paint_path(path, area_color);
                                        }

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
                                        builder.move_to(point(
                                            pt.x - px(MONITOR_SPARKLINE_DOT_HALF),
                                            pt.y,
                                        ));
                                        builder.line_to(point(
                                            pt.x + px(MONITOR_SPARKLINE_DOT_HALF),
                                            pt.y,
                                        ));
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
                                        // Explicit gap: break polyline instead of drawing 0.
                                        flush(&mut segment, window);
                                    }
                                }
                            }
                            flush(&mut segment, window);
                        }

                        // Hover vertical crosshair + active point markers.
                        if let Some(idx) = hovered_idx
                            && point_count > 0
                        {
                            let step = if point_count > 1 {
                                inner_w / ((point_count - 1) as f32)
                            } else {
                                0.0
                            };
                            let cx_pos = bounds.origin.x
                                + px(pad + (idx.min(point_count - 1) as f32) * step);
                            let mut rule = PathBuilder::stroke(px(CHART_CROSSHAIR_STROKE));
                            rule.move_to(point(cx_pos, bounds.origin.y + px(pad)));
                            rule.line_to(point(cx_pos, baseline_y));
                            if let Ok(path) = rule.build() {
                                window.paint_path(path, crosshair_color);
                            }
                            for (points, color) in &series {
                                if let Some(Some(norm)) = points.get(idx) {
                                    let py = bounds.origin.y
                                        + px(pad + inner_h * (1.0 - norm.clamp(0.0, 1.0)));
                                    let mut dot = PathBuilder::stroke(px(CHART_HOVER_DOT_STROKE));
                                    dot.move_to(point(cx_pos - px(CHART_HOVER_DOT_HALF), py));
                                    dot.line_to(point(cx_pos + px(CHART_HOVER_DOT_HALF), py));
                                    if let Ok(path) = dot.build() {
                                        window.paint_path(path, *color);
                                    }
                                }
                            }
                        }

                        // Interactive mouse hover tracker (notifies only on sample index change).
                        let view_move = view_weak.clone();
                        window.on_mouse_event(
                            move |event: &MouseMoveEvent, phase, _window, app| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let inside = bounds.contains(&event.position);
                                let next_idx = if inside && point_count > 0 {
                                    let rel_x = ((f32::from(event.position.x)
                                        - f32::from(bounds.origin.x)
                                        - pad)
                                        / inner_w)
                                        .clamp(0.0, 1.0);
                                    let idx = if point_count > 1 {
                                        (rel_x * (point_count - 1) as f32).round() as usize
                                    } else {
                                        0
                                    };
                                    Some(idx.min(point_count - 1))
                                } else {
                                    None
                                };
                                let _ = view_move.update(app, |view, cx| {
                                    let Some(st) = view.monitor.get_mut(session_id) else {
                                        return;
                                    };
                                    let desired = next_idx.map(|i| (kind, i));
                                    match (st.chart_hover, desired) {
                                        (cur, Some(next)) if cur != Some(next) => {
                                            st.chart_hover = Some(next);
                                            cx.notify();
                                        }
                                        (Some((k, _)), None) if k == kind => {
                                            st.chart_hover = None;
                                            cx.notify();
                                        }
                                        _ => {}
                                    }
                                });
                            },
                        );
                    },
                )
                .size_full(),
            );

        let show_mid_tick = height >= MONITOR_SPARKLINE_HEIGHT;
        let mut yaxis_col = div()
            .flex()
            .flex_col()
            .flex_none()
            .justify_between()
            .h(metrics.scale(height))
            .pr(metrics.scale(spacing::HAIRLINE))
            .text_right()
            .whitespace_nowrap()
            .font_family(crate::app::terminal::monospace_family())
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_MUTED))
            .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis"))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.top"))
                    .child(yaxis.0),
            );
        if show_mid_tick {
            yaxis_col = yaxis_col.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.mid"))
                    .child(yaxis.1),
            );
        }
        yaxis_col = yaxis_col.child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .debug_selector(move || format!("monitor.chart.{kind_id}.yaxis.bottom"))
                .child(yaxis.2),
        );

        let footer = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .h(metrics.scale(CHART_FOOTER_HEIGHT))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(move || format!("monitor.chart.{kind_id}.stats"))
                    .child(stats_line),
            )
            .when_some(tooltip_line, |slot, tip| {
                slot.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .px(metrics.scale(spacing::TIGHT))
                        .rounded(px(radius::SMALL))
                        .border_1()
                        .border_color(theme::swatch(palette::ACCENT))
                        .bg(theme::swatch(palette::ACCENT_TINT))
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::ACCENT_ON_TINT))
                        .truncate()
                        .debug_selector(move || format!("monitor.chart.{kind_id}.tooltip"))
                        .child(tip),
                )
            });

        div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(move || format!("monitor.chart.{kind_id}"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .child(yaxis_col)
                    .child(plot),
            )
            .child(footer)
    }

    // -----------------------------------------------------------------------
    // Processes Tab (R2)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn monitor_processes_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let sort_key = state.map(|s| s.process_sort_key).unwrap_or_default();
        let sort_desc = state.is_none_or(|s| s.process_sort_desc);
        let columns = self.monitor_process_columns(metrics);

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

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(6, metrics));
        };
        if let Some((tone, msg)) = st.process_notice.as_ref() {
            root = root.child(monitor_notice_strip(*tone, msg, metrics));
        }

        let filtered = st.filtered_processes();
        let visible = visible_processes_from(&filtered, st.selected_pid);
        let total = st.processes.len();
        let shown = filtered.len();
        let capped = shown > MAX_PROCESS_ROWS;
        let (running_count, zombie_count) = st.process_state_counts();
        let mut count_line = if capped {
            // A selection pinned past the cap is drawn too, so it is counted too.
            let drawn = visible.len();
            copy::fill(
                ux.process_cap,
                &[("shown", &drawn.to_string()), ("total", &shown.to_string())],
            )
        } else {
            copy::fill(
                ux.process_count,
                &[("shown", &shown.to_string()), ("total", &total.to_string())],
            )
        };
        if running_count > 0 {
            count_line.push_str(" · ");
            count_line.push_str(&copy::fill(
                ux.process_running_count,
                &[("count", &running_count.to_string())],
            ));
        }
        if zombie_count > 0 {
            count_line.push_str(" · ");
            count_line.push_str(&copy::fill(
                ux.process_zombie_count,
                &[("count", &zombie_count.to_string())],
            ));
        }

        let active_preset = st.process_filter_preset;
        let view_mode = st.process_view_mode;
        let wb = workbench_ux_for(self.workspace.locale());
        let mut preset_row = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.processes.presets".to_owned());
        let mut preset_chips = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE));
        for preset in ProcessFilterPreset::ALL {
            let label = match preset {
                ProcessFilterPreset::All => ux.process_filter_all,
                ProcessFilterPreset::Running => ux.process_filter_running,
                ProcessFilterPreset::HighCpu => ux.process_filter_high_cpu,
            };
            let active = preset == active_preset;
            let sel = format!("monitor.processes.preset.{}", preset.id());
            let mut chip = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .child(label);
            if active {
                chip = chip
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                chip = chip
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.process_filter_preset = preset;
                        cx.notify();
                    }));
            }
            preset_chips = preset_chips.child(chip);
        }

        let mut mode_chips = div()
            .flex()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.processes.view_mode".to_owned());
        for mode in [ProcessViewMode::Table, ProcessViewMode::Tree] {
            let label = match mode {
                ProcessViewMode::Table => wb.monitor_process_view_table,
                ProcessViewMode::Tree => wb.monitor_process_view_tree,
            };
            let active = mode == view_mode;
            let sel = format!("monitor.processes.view.{}", mode.id());
            let mut chip = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .px(metrics.scale(spacing::TIGHT))
                .py(metrics.scale(spacing::HAIRLINE))
                .rounded(px(radius::SMALL))
                .border_1()
                .border_color(theme::swatch(if active {
                    palette::ACCENT
                } else {
                    palette::BORDER
                }))
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .child(label);
            if active {
                chip = chip
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                chip = chip
                    .bg(theme::swatch(palette::CANVAS))
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.process_view_mode = mode;
                        cx.notify();
                    }));
            }
            mode_chips = mode_chips.child(chip);
        }
        preset_row = preset_row.child(preset_chips).child(mode_chips);

        root = root.child(preset_row).child(
            div()
                .flex_none()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(move || {
                    if capped {
                        "monitor.processes.cap".to_owned()
                    } else {
                        "monitor.processes.count".to_owned()
                    }
                })
                .child(count_line),
        );

        root = root.child(
            self.monitor_process_header(session_id, sort_key, sort_desc, columns, metrics, cx),
        );

        let mut list = div()
            .id("monitor.processes.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.processes_scroll.handle(fullscreen))
            .debug_selector(|| "monitor.processes.list".to_owned());

        let selected_pid = st.selected_pid;
        let actions_open = st.open_dropdown == Some(MonitorDropdown::ProcessActions);
        let can_act = connected && !st.process_action_busy;

        match view_mode {
            ProcessViewMode::Table => {
                if visible.is_empty() {
                    if total == 0 && st.last_error.is_none() && connected {
                        list = list.child(monitor_placeholders(6, metrics));
                    } else {
                        list = list.child(monitor_empty_row(ux.process_empty, metrics));
                    }
                } else {
                    for proc in visible {
                        let is_selected = selected_pid == Some(proc.pid);
                        list = list.child(self.monitor_process_row(
                            session_id,
                            proc,
                            None,
                            false,
                            is_selected,
                            columns,
                            metrics,
                            cx,
                        ));
                        if is_selected {
                            list = list.child(self.monitor_process_details(
                                session_id,
                                kind,
                                proc,
                                can_act,
                                actions_open,
                                metrics,
                                cx,
                            ));
                        }
                    }
                }
            }
            ProcessViewMode::Tree => {
                let tree = st.filtered_process_tree();
                if tree.is_empty() {
                    if total == 0 && st.last_error.is_none() && connected {
                        list = list.child(monitor_placeholders(6, metrics));
                    } else {
                        list = list.child(monitor_empty_row(ux.process_empty, metrics));
                    }
                } else {
                    let mut rendered_selected = false;
                    for (tree_row, proc) in tree.iter().take(MAX_PROCESS_ROWS) {
                        let is_selected = selected_pid == Some(proc.pid);
                        if is_selected {
                            rendered_selected = true;
                        }
                        let collapsed = st.collapsed_tree_pids.contains(&proc.pid);
                        list = list.child(self.monitor_process_row(
                            session_id,
                            proc,
                            Some(tree_row),
                            collapsed,
                            is_selected,
                            columns,
                            metrics,
                            cx,
                        ));
                        if is_selected {
                            list = list.child(self.monitor_process_details(
                                session_id,
                                kind,
                                proc,
                                can_act,
                                actions_open,
                                metrics,
                                cx,
                            ));
                        }
                    }
                    if !rendered_selected
                        && let Some(pid) = selected_pid
                        && let Some((tree_row, proc)) = tree
                            .iter()
                            .skip(MAX_PROCESS_ROWS)
                            .find(|(_, p)| p.pid == pid)
                    {
                        let collapsed = st.collapsed_tree_pids.contains(&proc.pid);
                        list = list
                            .child(self.monitor_process_row(
                                session_id,
                                proc,
                                Some(tree_row),
                                collapsed,
                                true,
                                columns,
                                metrics,
                                cx,
                            ))
                            .child(self.monitor_process_details(
                                session_id,
                                kind,
                                proc,
                                can_act,
                                actions_open,
                                metrics,
                                cx,
                            ));
                    }
                }
            }
        }

        root.child(list)
    }

    fn monitor_process_header(
        &self,
        session_id: SessionId,
        sort_key: ProcessSortKey,
        sort_desc: bool,
        columns: ProcessColumns,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let column = |key: Option<ProcessSortKey>,
                      label: &'static str,
                      width: Option<f32>,
                      right: bool|
         -> AnyElement {
            let active = key == Some(sort_key);
            let arrow = if active {
                if sort_desc { " ↓" } else { " ↑" }
            } else {
                ""
            };
            let mut cell = div()
                .truncate()
                .text_size(metrics.caption_size())
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(theme::swatch(if active {
                    palette::TEXT_PRIMARY
                } else {
                    palette::TEXT_MUTED
                }))
                .child(format!("{label}{arrow}"));
            cell = match width {
                Some(w) => cell.flex_none().w(metrics.scale(w)),
                None => cell.flex_1().min_w_0(),
            };
            if right {
                cell = cell.text_right();
            }
            match key {
                Some(key) => {
                    let sel = format!("monitor.processes.sort.{}", key.id());
                    self.monitor_stop(cell.id(SharedString::from(sel.clone())))
                        .debug_selector(move || sel.clone())
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.toggle_process_sort(key);
                            cx.notify();
                        }))
                        .into_any_element()
                }
                None => cell
                    .debug_selector(move || format!("monitor.processes.column.{label}"))
                    .into_any_element(),
            }
        };
        let mut cells = vec![
            column(
                Some(ProcessSortKey::Pid),
                ux.sort_pid,
                Some(COL_PID_WIDTH),
                true,
            ),
            column(Some(ProcessSortKey::Name), ux.sort_name, None, false),
        ];
        let wide = columns == ProcessColumns::Wide;
        if wide {
            cells.push(column(None, ux.process_cmdline, None, false));
        }
        if columns != ProcessColumns::Narrow {
            cells.push(column(
                Some(ProcessSortKey::User),
                ux.sort_user,
                Some(COL_USER_WIDTH),
                false,
            ));
        }
        if wide {
            cells.push(column(None, ux.process_state, Some(COL_STATE_WIDTH), false));
            cells.push(column(
                None,
                ux.process_elapsed,
                Some(COL_ELAPSED_WIDTH),
                true,
            ));
        }
        cells.push(column(
            Some(ProcessSortKey::Cpu),
            SORT_CPU,
            Some(COL_PCT_WIDTH),
            true,
        ));
        cells.push(column(
            Some(ProcessSortKey::Mem),
            ux.sort_mem,
            Some(COL_PCT_WIDTH),
            true,
        ));
        if columns != ProcessColumns::Narrow {
            cells.push(column(
                Some(ProcessSortKey::Rss),
                ux.sort_rss,
                Some(COL_RSS_WIDTH),
                true,
            ));
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .pb(metrics.scale(spacing::HAIRLINE))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "monitor.processes.header".to_owned())
            .children(cells)
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_process_row(
        &self,
        session_id: SessionId,
        proc: &ProcessEntry,
        tree_row: Option<&ProcessTreeRow>,
        tree_collapsed: bool,
        is_selected: bool,
        columns: ProcessColumns,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ux = monitor_ux_for(self.workspace.locale());
        let pid = proc.pid;
        let number = |text: String, width: f32| {
            div()
                .flex_none()
                .w(metrics.scale(width))
                .truncate()
                .text_right()
                .font_family(crate::app::terminal::monospace_family())
                .child(text)
        };
        let user = if proc.user.trim().is_empty() {
            ux.metric_unavailable.to_owned()
        } else {
            proc.user.clone()
        };
        let rss = proc.rss_kib.map_or_else(
            || ux.metric_unavailable.to_owned(),
            |kib| format_bytes(kib.saturating_mul(1024)),
        );
        let ancestor_only = tree_row.is_some_and(|r| !r.is_direct_match);
        let name_color = if is_selected {
            palette::ACCENT_ON_TINT
        } else if ancestor_only {
            palette::TEXT_MUTED
        } else {
            palette::TEXT_PRIMARY
        };
        let mut name_cell = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(spacing::HAIRLINE));
        if let Some(tr) = tree_row {
            let indent_steps = tr.depth.min(6) as f32;
            if indent_steps > 0.0 {
                name_cell = name_cell.pl(metrics.scale(TREE_INDENT_STEP) * indent_steps);
            }
            if tr.has_children {
                let toggle_icon = if tree_collapsed {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                };
                name_cell = name_cell.child(
                    div()
                        .id(SharedString::from(format!(
                            "monitor.process.tree.toggle.{pid}"
                        )))
                        .debug_selector(move || format!("monitor.process.tree.toggle.{pid}"))
                        .flex_none()
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                            st.toggle_tree_node(pid);
                            cx.notify();
                        }))
                        .child(icons::icon(
                            toggle_icon,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )),
                );
            }
        }
        name_cell = name_cell.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(if ancestor_only {
                    FontWeight::NORMAL
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(theme::swatch(name_color))
                .child(proc.command.clone()),
        );

        let mut row = div()
            .id(SharedString::from(format!("monitor.process.{pid}")))
            .debug_selector(move || format!("monitor.process.{pid}"))
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::TIGHT))
            .py(metrics.scale(spacing::HAIRLINE))
            .rounded(px(radius::SMALL))
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .cursor_pointer()
            .when(is_selected, |row| {
                row.bg(theme::swatch(palette::ACCENT_TINT))
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT))
            })
            .when(!is_selected, |row| {
                row.hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                st.selected_pid = if st.selected_pid == Some(pid) {
                    None
                } else {
                    Some(pid)
                };
                if st.open_dropdown == Some(MonitorDropdown::ProcessActions) {
                    st.open_dropdown = None;
                }
                cx.notify();
            }))
            .child(number(pid.to_string(), COL_PID_WIDTH))
            .child(name_cell);
        let wide = columns == ProcessColumns::Wide;
        if wide {
            row = row.child(
                div()
                    .debug_selector(move || format!("monitor.process.{pid}.command"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(crate::app::terminal::monospace_family())
                    .child(proc.command_line.clone()),
            );
        }
        if columns != ProcessColumns::Narrow {
            row = row.child(
                div()
                    .flex_none()
                    .w(metrics.scale(COL_USER_WIDTH))
                    .truncate()
                    .child(user),
            );
        }
        if wide {
            let state = if proc.state.trim().is_empty() {
                ux.metric_unavailable.to_owned()
            } else {
                proc.state.clone()
            };
            let elapsed = proc
                .elapsed
                .clone()
                .unwrap_or_else(|| ux.metric_unavailable.to_owned());
            row = row
                .child(
                    div()
                        .flex_none()
                        .w(metrics.scale(COL_STATE_WIDTH))
                        .truncate()
                        .child(state),
                )
                .child(number(elapsed, COL_ELAPSED_WIDTH));
        }
        row = row
            .child(number(
                format_percent(proc.cpu_percent, ux.metric_unavailable),
                COL_PCT_WIDTH,
            ))
            .child(number(
                format_percent(proc.mem_percent, ux.metric_unavailable),
                COL_PCT_WIDTH,
            ));
        if columns != ProcessColumns::Narrow {
            row = row.child(number(rss, COL_RSS_WIDTH));
        }
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_process_details(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        proc: &ProcessEntry,
        can_act: bool,
        actions_open: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let pid = proc.pid;
        let placeholder = ux.metric_unavailable;
        let text_or = |value: &str| {
            if value.trim().is_empty() {
                placeholder.to_owned()
            } else {
                value.to_owned()
            }
        };
        let pairs: Vec<(&str, String)> = vec![
            (ux.process_pid, pid.to_string()),
            (
                ux.process_ppid,
                proc.ppid
                    .map_or_else(|| placeholder.to_owned(), |p| p.to_string()),
            ),
            (ux.process_user, text_or(&proc.user)),
            (ux.process_state, text_or(&proc.state)),
            (
                ux.process_cpu,
                format_percent(proc.cpu_percent, placeholder),
            ),
            (
                ux.process_mem,
                format_percent(proc.mem_percent, placeholder),
            ),
            (
                ux.process_rss,
                proc.rss_kib.map_or_else(
                    || placeholder.to_owned(),
                    |kib| format_bytes(kib.saturating_mul(1024)),
                ),
            ),
            (
                ux.process_elapsed,
                proc.elapsed
                    .clone()
                    .unwrap_or_else(|| placeholder.to_owned()),
            ),
        ];
        let mut grid = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.process.details".to_owned());
        for pair in pairs.chunks(2) {
            let mut row = div()
                .flex()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::SNUG));
            for (key, value) in pair {
                row = row.child(
                    monitor_kv_row(key, value.clone(), metrics)
                        .flex_1()
                        .min_w_0(),
                );
            }
            grid = grid.child(row);
        }

        let command_line = proc.command_line.clone();
        let cmd_for_copy = command_line.clone();
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::HAIRLINE))
            .child(
                self.monitor_stop(
                    components::compact_button(ux.copy_pid, Variant::Secondary, metrics).id(
                        SharedString::from(format!("monitor.process.copy_pid.{pid}")),
                    ),
                )
                .debug_selector(|| "monitor.process.copy_pid".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(pid.to_string()));
                    view.mark_copied_feedback("monitor.pid", cx);
                })),
            )
            .child(
                self.monitor_stop(
                    components::compact_button(ux.copy_command, Variant::Secondary, metrics).id(
                        SharedString::from(format!("monitor.process.copy_cmd.{pid}")),
                    ),
                )
                .debug_selector(|| "monitor.process.copy_cmd".to_owned())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cmd_for_copy.clone()));
                    view.mark_copied_feedback("monitor.cmd", cx);
                })),
            )
            .when(self.ai_enabled, |row| {
                let proc_for_ai = proc.clone();
                row.child(
                    self.monitor_stop(
                        components::compact_button(ux.ask_ai, Variant::Secondary, metrics)
                            .id(SharedString::from(format!("monitor.process.ask_ai.{pid}"))),
                    )
                    .debug_selector(|| "monitor.process.ask_ai".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_ask_ai_about_process(session_id, kind, &proc_for_ai, cx);
                    })),
                )
            });

        let available = process_actions_for(kind);
        let mut menu = None;
        if let [only] = available {
            // A platform with a single action (Windows: End process) shows it directly.
            let action = *only;
            let selector = process_action_selector(action);
            let entry = proc.clone();
            let debug = selector.clone();
            let button = components::compact_button(
                process_action_label(action, ux),
                Variant::Danger,
                metrics,
            )
            .id(SharedString::from(format!("{selector}.{pid}")))
            .debug_selector(move || debug.clone());
            let button = if can_act {
                self.monitor_stop(button)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.monitor_request_process_action(session_id, &entry, action, cx);
                    }))
            } else {
                button.opacity(0.45).cursor_default()
            };
            actions = actions.child(button);
        } else {
            let trigger = monitor_dropdown_trigger(
                "monitor.process.actions",
                ux.send_signal.to_owned(),
                actions_open,
                metrics,
            );
            // The menu opens even while actions are unavailable, so the platform's signals
            // stay discoverable; its rows only act on a live session (R2).
            let trigger = self
                .monitor_stop(trigger)
                .when(!can_act, |trigger| trigger.opacity(0.6))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.monitor_toggle_dropdown(session_id, MonitorDropdown::ProcessActions, cx);
                }));
            actions = actions.child(trigger);
            if actions_open {
                let items = available
                    .iter()
                    .map(|&action| {
                        let entry = proc.clone();
                        let on_pick: MenuPick = Box::new(move |view, cx| {
                            view.monitor_request_process_action(session_id, &entry, action, cx);
                        });
                        (
                            process_action_label(action, ux),
                            process_action_selector(action),
                            false,
                            on_pick,
                        )
                    })
                    .collect();
                menu = Some(self.monitor_dropdown_menu(
                    "monitor.process.actions.menu",
                    items,
                    metrics,
                    cx,
                ));
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(metrics.scale(spacing::TIGHT))
            .mx(metrics.scale(spacing::HAIRLINE))
            .mb(metrics.scale(spacing::HAIRLINE))
            .p(metrics.scale(spacing::SNUG))
            .rounded(px(radius::SMALL))
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::CANVAS))
            .child(grid)
            .child(
                div()
                    .whitespace_normal()
                    .p(metrics.scale(spacing::HAIRLINE))
                    .rounded(px(radius::SMALL))
                    .bg(theme::swatch(palette::SURFACE))
                    .text_size(metrics.caption_size())
                    .font_family(crate::app::terminal::monospace_family())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "monitor.process.cmdline".to_owned())
                    .child(command_line),
            )
            .child(actions)
            .children(menu)
    }

    // -----------------------------------------------------------------------
    // Listening Ports & Connections Tab (R9, R10)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn monitor_ports_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let state = self.monitor.get(session_id);

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.scale(spacing::SNUG))
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "monitor.ports".to_owned());

        if let Some(field) = self.monitor_ports_filter_field.as_ref() {
            root = root.child(
                div()
                    .flex_none()
                    .debug_selector(|| "monitor.ports.filter".to_owned())
                    .child(field.clone()),
            );
        }

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(4, metrics));
        };

        match &st.ports {
            MonitorModuleStatus::NotProbed => {
                if connected && st.last_error.is_none() {
                    return root.child(monitor_placeholders(4, metrics));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                return root.child(self.monitor_module_degraded_card(
                    "monitor.ports.unavailable",
                    wb.monitor_ports_unavailable,
                    reason,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                return root.child(self.monitor_module_degraded_card(
                    "monitor.ports.error",
                    wb.monitor_ports_unavailable,
                    detail,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Available(_) => {}
        }

        let entries = st.filtered_ports();
        let mut list = div()
            .id("monitor.ports.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.ports_scroll.handle(fullscreen))
            .gap(metrics.scale(spacing::HAIRLINE))
            .debug_selector(|| "monitor.ports.list".to_owned());

        if entries.is_empty() {
            list = list.child(monitor_empty_row(wb.monitor_ports_empty, metrics));
        } else {
            for (idx, entry) in entries.into_iter().enumerate() {
                let proc_label = match (entry.pid, entry.process_name.as_deref()) {
                    (Some(pid), Some(name)) => format!("{name} ({pid})"),
                    (Some(pid), None) => format!("PID {pid}"),
                    (None, Some(name)) => name.to_owned(),
                    (None, None) => ux.metric_unavailable.to_owned(),
                };
                let bind = format!("{}:{}", entry.local_address, entry.local_port);
                let mut actions = div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.scale(spacing::HAIRLINE));
                if kind == MonitorSourceKind::Ssh && entry.protocol.is_tcp() {
                    let target_host = entry.forward_target_host().to_owned();
                    let target_port = entry.local_port;
                    let hint = entry.process_name.clone();
                    actions = actions.child(
                        self.monitor_stop(
                            components::compact_button(
                                wb.monitor_forward_port,
                                Variant::Secondary,
                                metrics,
                            )
                            .id(SharedString::from(format!("monitor.port.forward.{idx}"))),
                        )
                        .debug_selector(move || format!("monitor.port.forward.{idx}"))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.open_forward_prefilled(
                                session_id,
                                &target_host,
                                target_port,
                                hint.as_deref(),
                                cx,
                            );
                        })),
                    );
                }
                if self.ai_enabled {
                    let entry_for_ai = entry.clone();
                    actions = actions.child(
                        self.monitor_stop(
                            components::icon_only_button(Icon::Sparkle, metrics)
                                .id(SharedString::from(format!("monitor.port.ask_ai.{idx}"))),
                        )
                        .debug_selector(move || format!("monitor.port.ask_ai.{idx}"))
                        .tooltip(components::tooltip(wb.monitor_ask_ai_port))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_ask_ai_about_port(session_id, kind, &entry_for_ai, cx);
                        })),
                    );
                }

                list = list.child(
                    monitor_card(metrics)
                        .debug_selector(move || format!("monitor.port.{idx}"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(metrics.scale(spacing::TIGHT))
                                        .child(
                                            div()
                                                .flex_none()
                                                .w(metrics.scale(PORT_PROTO_WIDTH))
                                                .text_center()
                                                .px(metrics.scale(spacing::HAIRLINE))
                                                .rounded(px(radius::SMALL))
                                                .bg(theme::swatch(palette::SURFACE_HOVER))
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .text_size(metrics.caption_size())
                                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                                .child(entry.protocol.label()),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(
                                                    crate::app::terminal::monospace_family(),
                                                )
                                                .text_size(metrics.caption_size())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                                .child(bind),
                                        ),
                                )
                                .child(components::tag(entry.state.clone(), metrics)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(monitor_detail_line(proc_label, metrics))
                                .child(actions),
                        ),
                );
            }
        }

        root.child(list)
    }

    // -----------------------------------------------------------------------
    // System Services Tab (R9, R10)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn monitor_services_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let ux = monitor_ux_for(locale);
        let wb = workbench_ux_for(locale);
        let state = self.monitor.get(session_id);
        let local = kind == MonitorSourceKind::Local;

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "monitor.services".to_owned());

        let service_priv = state.map(|s| s.service_privilege).unwrap_or_default();
        let narrow = self.monitor_surface_width(metrics) < metrics.scale(MONITOR_NARROW_WIDTH);
        if let Some(field) = self.monitor_services_filter_field.as_ref() {
            let mut top_row = div()
                .flex()
                .flex_wrap()
                .flex_none()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_1()
                        .min_w(metrics.scale(MONITOR_FILTER_MIN_WIDTH))
                        .debug_selector(|| "monitor.services.filter".to_owned())
                        .child(field.clone()),
                );
            if !local {
                let user_label = if narrow {
                    ux.privilege_user_short
                } else {
                    ux.privilege_user
                };
                let sudo_label = if narrow {
                    PRIVILEGE_SUDO_SHORT
                } else {
                    ux.privilege_sudo
                };
                top_row = top_row.child(
                    div()
                        .id("monitor.services.priv.group")
                        .debug_selector(|| "monitor.services.priv.group".to_owned())
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .tooltip(components::tooltip(ux.privilege_hint))
                        .child(self.monitor_service_priv_chip(
                            session_id,
                            ServicePrivilege::CurrentUser,
                            user_label,
                            service_priv == ServicePrivilege::CurrentUser,
                            "monitor.services.priv.user",
                            narrow,
                            metrics,
                            cx,
                        ))
                        .child(self.monitor_service_priv_chip(
                            session_id,
                            ServicePrivilege::Sudo,
                            sudo_label,
                            service_priv == ServicePrivilege::Sudo,
                            "monitor.services.priv.sudo",
                            narrow,
                            metrics,
                            cx,
                        )),
                );
            }
            root = root.child(top_row);
        }

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(4, metrics));
        };

        let active_filter = st.service_state_filter;
        let mut filter_chips = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.services.filters".to_owned());
        for filter in ServiceFilterState::ALL {
            let label = match filter {
                ServiceFilterState::All => wb.monitor_services_filter_all,
                ServiceFilterState::Active => wb.monitor_services_filter_active,
                ServiceFilterState::Failed => wb.monitor_services_filter_failed,
            };
            let active = filter == active_filter;
            let sel = format!("monitor.services.filter.{}", filter.id());
            let mut chip = self
                .monitor_stop(div().id(SharedString::from(sel.clone())))
                .debug_selector(move || sel.clone())
                .min_h(metrics.hit_target())
                .flex()
                .items_center()
                .px(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_small())
                .text_size(metrics.caption_size())
                .cursor_pointer()
                .child(label);
            if active {
                chip = chip
                    .bg(theme::swatch(palette::ACCENT_TINT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::ACCENT_ON_TINT));
            } else {
                chip = chip
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .hover(|s| {
                        s.bg(theme::swatch(palette::SURFACE_HOVER))
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                        st.service_state_filter = filter;
                        cx.notify();
                    }));
            }
            filter_chips = filter_chips.child(chip);
        }

        let overview = match &st.services {
            MonitorModuleStatus::NotProbed => {
                root = root.child(filter_chips);
                if connected && st.last_error.is_none() {
                    return root.child(monitor_placeholders(4, metrics));
                }
                return root;
            }
            MonitorModuleStatus::Unavailable { reason } => {
                root = root.child(filter_chips);
                return root.child(self.monitor_module_degraded_card(
                    "monitor.services.unavailable",
                    wb.monitor_services_unavailable,
                    reason,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Error { detail } => {
                root = root.child(filter_chips);
                return root.child(self.monitor_module_degraded_card(
                    "monitor.services.error",
                    wb.monitor_services_unavailable,
                    detail,
                    connected,
                    metrics,
                    cx,
                ));
            }
            MonitorModuleStatus::Available(overview) => overview,
        };

        let manager = overview.manager;
        let (total, active_count, failed_count) = st.service_state_counts();
        root = root.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(filter_chips)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "monitor.services.summary".to_owned())
                        .child(format!(
                            "{} · {total} · {} {active_count} · {} {failed_count}",
                            manager.label(),
                            wb.monitor_services_filter_active,
                            wb.monitor_services_filter_failed
                        )),
                ),
        );

        if let Some((tone, msg)) = st.service_notice.as_ref() {
            root = root.child(
                monitor_notice_strip(*tone, msg, metrics)
                    .debug_selector(|| "monitor.services.notice".to_owned()),
            );
        }

        let can_act = connected && !st.service_action_busy;
        let services = st.filtered_services();
        let mut list = div()
            .id("monitor.services.list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(st.services_scroll.handle(fullscreen))
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.services.list".to_owned());

        if services.is_empty() {
            list = list.child(monitor_empty_row(wb.monitor_services_empty, metrics));
        } else {
            for (idx, svc) in services.into_iter().take(MAX_PROCESS_ROWS).enumerate() {
                let mut actions = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(metrics.space(spacing::HAIRLINE));

                let mut lifecycle: Vec<ServiceAction> = Vec::with_capacity(4);
                match svc.state {
                    ServiceState::Active | ServiceState::Activating => {
                        lifecycle.push(ServiceAction::Restart);
                        if ServiceAction::Reload.supported_by(manager) {
                            lifecycle.push(ServiceAction::Reload);
                        }
                        lifecycle.push(ServiceAction::Stop);
                    }
                    _ => {
                        lifecycle.push(ServiceAction::Start);
                        lifecycle.push(ServiceAction::Restart);
                    }
                }
                for action in lifecycle {
                    if !action.supported_by(manager) {
                        continue;
                    }
                    let unit = svc.name.clone();
                    let label = service_action_label(action, ux);
                    let variant = if action == ServiceAction::Stop {
                        Variant::Danger
                    } else {
                        Variant::Secondary
                    };
                    let sel = format!("monitor.service.{}.{idx}", action.id());
                    actions = actions.child(
                        components::compact_button(label, variant, metrics)
                            .id(SharedString::from(sel.clone()))
                            .debug_selector(move || sel.clone())
                            .when(!can_act, |b| b.opacity(0.45).cursor_default())
                            .when(can_act, |b| {
                                self.monitor_stop(b)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.monitor_request_service_action(
                                            session_id,
                                            manager,
                                            action,
                                            unit.clone(),
                                            cx,
                                        );
                                    }))
                            }),
                    );
                }

                if manager == ServiceManagerKind::Systemd {
                    let unit = svc.name.clone();
                    actions = actions.child(
                        components::compact_button(
                            wb.monitor_services_view_logs,
                            Variant::Secondary,
                            metrics,
                        )
                        .id(SharedString::from(format!("monitor.service.logs.{idx}")))
                        .debug_selector(move || format!("monitor.service.logs.{idx}"))
                        .when(!connected, |b| b.opacity(0.45).cursor_default())
                        .when(connected, |b| {
                            self.monitor_stop(b)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.monitor_open_service_logs(session_id, kind, &unit, cx);
                                }))
                        }),
                    );
                }
                if self.ai_enabled {
                    let svc_for_ai = svc.clone();
                    actions = actions.child(
                        self.monitor_stop(
                            components::icon_only_button(Icon::Sparkle, metrics)
                                .id(SharedString::from(format!("monitor.service.ask_ai.{idx}"))),
                        )
                        .debug_selector(move || format!("monitor.service.ask_ai.{idx}"))
                        .tooltip(components::tooltip(wb.monitor_ask_ai_service))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.monitor_ask_ai_about_service(
                                session_id,
                                kind,
                                manager,
                                &svc_for_ai,
                                cx,
                            );
                        })),
                    );
                }
                let state_tag = monitor_service_state_tag(svc.state, &svc.sub_state, metrics);
                list = list.child(
                    monitor_card(metrics)
                        .debug_selector(move || format!("monitor.service.{idx}"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(metrics.space(spacing::TIGHT))
                                .child(monitor_title_line(svc.name.clone(), metrics))
                                .child(state_tag),
                        )
                        .when(!svc.description.trim().is_empty(), |card| {
                            card.child(monitor_detail_line(svc.description.clone(), metrics))
                        })
                        .child(div().flex().items_center().justify_end().child(actions)),
                );
            }
        }

        root.child(list)
    }

    /// Isolated inline degraded explanation card for one unavailable R9 sub-module (R9).
    fn monitor_module_degraded_card(
        &self,
        selector: &'static str,
        title: &'static str,
        reason: &str,
        connected: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let mut card = monitor_card(metrics)
            .debug_selector(move || selector.to_owned())
            .child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(title),
            );
        if !reason.trim().is_empty() {
            card = card.child(
                div()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(reason.to_owned()),
            );
        }
        if connected {
            card = card.child(
                div().flex().child(
                    self.monitor_stop(
                        components::compact_button(ux.retry, Variant::Secondary, metrics)
                            .id(SharedString::from(format!("{selector}.retry"))),
                    )
                    .on_click(cx.listener(|view, _, _, cx| view.monitor_refresh_now(cx))),
                ),
            );
        }
        card
    }

    // -----------------------------------------------------------------------
    // Containers Tab (R2, R9, R10)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn monitor_containers_view(
        &self,
        session_id: SessionId,
        kind: MonitorSourceKind,
        connected: bool,
        fullscreen: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Div {
        let ux = monitor_ux_for(self.workspace.locale());
        let state = self.monitor.get(session_id);
        let engine_pref = state.map(|s| s.engine_pref).unwrap_or_default();
        let privilege = state.map(|s| s.privilege).unwrap_or_default();
        let sub_tab = state.map(|s| s.container_sub_tab).unwrap_or_default();
        let action_busy = state.is_some_and(|s| s.container_action_busy);
        let local = kind == MonitorSourceKind::Local;
        let narrow = self.monitor_surface_width(metrics) < metrics.scale(MONITOR_NARROW_WIDTH);
        let docker_label = if narrow {
            ENGINE_DOCKER_SHORT
        } else {
            ux.engine_docker
        };
        let podman_label = if narrow {
            ENGINE_PODMAN_SHORT
        } else {
            ux.engine_podman
        };
        let user_label = if narrow {
            ux.privilege_user_short
        } else {
            ux.privilege_user
        };
        let sudo_label = if narrow {
            PRIVILEGE_SUDO_SHORT
        } else {
            ux.privilege_sudo
        };

        // Compact 2-row Containers header (R8):
        // Row 1: Engine selector + optional SSH privilege selector (compact chips + wrap guard
        // so 300px SSH right docks fit cleanly in EN/ZH across zoom tiers without clipping).
        // Row 2: Sub-tabs (Containers/Images/Networks/Volumes) + inline filter field with
        // minimum usable width so the filter never gets crushed in narrow docks.
        let mut engine_bar = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.controls".to_owned())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Auto,
                        ux.engine_auto,
                        engine_pref == ContainerEnginePreference::Auto,
                        "monitor.containers.engine.auto",
                        narrow,
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Docker,
                        docker_label,
                        engine_pref == ContainerEnginePreference::Docker,
                        "monitor.containers.engine.docker",
                        narrow,
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_engine_chip(
                        session_id,
                        ContainerEnginePreference::Podman,
                        podman_label,
                        engine_pref == ContainerEnginePreference::Podman,
                        "monitor.containers.engine.podman",
                        narrow,
                        metrics,
                        cx,
                    )),
            );
        // This machine always runs the engine as the current user: no sudo (R2).
        if !local {
            engine_bar = engine_bar.child(
                div()
                    .id("monitor.containers.priv.group")
                    .debug_selector(|| "monitor.containers.priv.group".to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .tooltip(components::tooltip(ux.privilege_hint))
                    .child(self.monitor_priv_chip(
                        session_id,
                        ContainerPrivilege::CurrentUser,
                        user_label,
                        privilege == ContainerPrivilege::CurrentUser,
                        "monitor.containers.priv.user",
                        narrow,
                        metrics,
                        cx,
                    ))
                    .child(self.monitor_priv_chip(
                        session_id,
                        ContainerPrivilege::Sudo,
                        sudo_label,
                        privilege == ContainerPrivilege::Sudo,
                        "monitor.containers.priv.sudo",
                        narrow,
                        metrics,
                        cx,
                    )),
            );
        }

        let mut sub_tabs = div()
            .flex()
            .flex_wrap()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE));
        for tab in ContainerSubTab::ALL {
            let active = tab == sub_tab;
            let label = match tab {
                ContainerSubTab::Containers => ux.sub_containers,
                ContainerSubTab::Images => ux.sub_images,
                ContainerSubTab::Networks => ux.sub_networks,
                ContainerSubTab::Volumes => ux.sub_volumes,
            };
            let sel = format!("monitor.containers.sub.{}", tab.id());
            sub_tabs = sub_tabs.child(
                self.monitor_stop(div().id(SharedString::from(sel.clone())))
                    .debug_selector(move || sel.clone())
                    .min_h(metrics.hit_target())
                    .flex()
                    .items_center()
                    .px(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_small())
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

        let mut sub_row = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.sub_row".to_owned())
            .child(sub_tabs);
        if let Some(field) = self.monitor_container_filter_field.as_ref() {
            sub_row = sub_row.child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(MONITOR_FILTER_MIN_WIDTH))
                    .debug_selector(|| "monitor.containers.filter".to_owned())
                    .child(field.clone()),
            );
        }

        let header = div()
            .flex()
            .flex_none()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::HAIRLINE))
            .debug_selector(|| "monitor.containers.header".to_owned())
            .child(engine_bar)
            .child(sub_row);

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(metrics.space(spacing::SNUG))
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "monitor.containers".to_owned())
            .child(header);

        if let Some(problem) = self.monitor_problem(session_id, kind, connected, metrics, cx) {
            root = root.child(problem);
        }

        let Some(st) = state else {
            return root.child(monitor_placeholders(3, metrics));
        };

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
            .track_scroll(st.container_scrolls[sub_tab as usize].handle(fullscreen))
            .gap(metrics.scale(spacing::HAIRLINE));
        let two_columns = self.monitor_two_columns(metrics);
        let mut cards: Vec<Div> = Vec::new();

        let Some(overview) = st.container_overview.as_ref() else {
            if connected && st.last_error.is_none() {
                list = list.child(monitor_placeholders(3, metrics));
            }
            return root.child(list);
        };

        let engine = overview.engine;
        let active_priv = overview.privilege;
        let can_act = connected && !action_busy;

        match sub_tab {
            ContainerSubTab::Containers => {
                let wb = workbench_ux_for(self.workspace.locale());
                if let Some(reason) = st.container_runtime.stats.reason() {
                    list = list.child(
                        div()
                            .px(metrics.scale(spacing::TIGHT))
                            .py(metrics.scale(spacing::HAIRLINE))
                            .rounded(px(radius::SMALL))
                            .border_1()
                            .border_color(theme::swatch(palette::BORDER))
                            .bg(theme::swatch(palette::CANVAS))
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_MUTED))
                            .debug_selector(|| "monitor.containers.stats.unavailable".to_owned())
                            .child(format!("{}: {reason}", wb.monitor_container_stats_label)),
                    );
                }
                let items = st.filtered_containers();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for item in items {
                    let running = item.state == "running";
                    let cid = item.id.clone();
                    let cname = if item.name.is_empty() {
                        item.id.clone()
                    } else {
                        item.name.clone()
                    };
                    let live_stats = st.container_runtime.stats_for(&item.id);
                    let mounts = st.container_runtime.mounts_for(&item.id);
                    let port_mappings = item.port_mappings();

                    let mut actions = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(metrics.scale(spacing::HAIRLINE));

                    let mut terminal_actions = vec![(true, ux.action_logs, "logs")];
                    if running {
                        terminal_actions.push((false, ux.action_shell, "shell"));
                    }
                    for (logs, label, tag) in terminal_actions {
                        let open_cid = cid.clone();
                        let open_name = cname.clone();
                        actions = actions.child(
                            components::compact_button(label, Variant::Secondary, metrics)
                                .id(SharedString::from(format!("monitor.ctr.{tag}.{cid}")))
                                .debug_selector(move || format!("monitor.ctr.{tag}"))
                                .when(!connected, |b| b.opacity(0.45).cursor_default())
                                .when(connected, |b| {
                                    self.monitor_stop(b).on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.monitor_open_container_command(
                                                session_id,
                                                engine,
                                                active_priv,
                                                &open_cid,
                                                &open_name,
                                                logs,
                                                cx,
                                            );
                                        },
                                    ))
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
                            btn = self.monitor_stop(btn).on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.monitor_request_container_action(
                                        session_id,
                                        engine,
                                        active_priv,
                                        act,
                                        act_cid.clone(),
                                        act_cname.clone(),
                                        cx,
                                    );
                                },
                            ));
                        } else {
                            btn = btn.opacity(0.45).cursor_default();
                        }
                        actions = actions.child(btn);
                    }

                    if self.ai_enabled {
                        let item_for_ai = item.clone();
                        let stats_for_ai = live_stats.cloned();
                        let mounts_for_ai = mounts.map(<[ContainerMountSummary]>::to_vec);
                        let ask_cid = cid.clone();
                        actions = actions.child(
                            self.monitor_stop(
                                components::compact_button(ux.ask_ai, Variant::Secondary, metrics)
                                    .id(SharedString::from(format!("monitor.ctr.ask_ai.{cid}"))),
                            )
                            .debug_selector(move || format!("monitor.ctr.ask_ai.{ask_cid}"))
                            .tooltip(components::tooltip(wb.monitor_ask_ai_container))
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.monitor_ask_ai_about_container(
                                        session_id,
                                        kind,
                                        &item_for_ai,
                                        stats_for_ai.as_ref(),
                                        mounts_for_ai.as_deref(),
                                        cx,
                                    );
                                },
                            )),
                        );
                    }

                    let mut card = monitor_card(metrics)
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
                                        .child(cname.clone()),
                                )
                                .child(monitor_container_state_tag(&item.state, metrics)),
                        )
                        .child(monitor_detail_line(
                            format!("{} · {}", item.image, item.status),
                            metrics,
                        ));

                    if let Some(stats) = live_stats {
                        let stats_cid = cid.clone();
                        let mut parts = vec![
                            format!(
                                "CPU {}",
                                format_percent(stats.cpu_percent, ux.metric_unavailable)
                            ),
                            if stats.mem_usage_text.is_empty() {
                                format!(
                                    "MEM {}",
                                    format_percent(stats.mem_percent, ux.metric_unavailable)
                                )
                            } else {
                                format!(
                                    "MEM {} ({})",
                                    stats.mem_usage_text,
                                    format_percent(stats.mem_percent, ux.metric_unavailable)
                                )
                            },
                        ];
                        if !stats.net_io_text.is_empty() {
                            parts.push(format!("NET {}", stats.net_io_text));
                        }
                        if !stats.block_io_text.is_empty() {
                            parts.push(format!("BLK {}", stats.block_io_text));
                        }
                        card = card.child(
                            div()
                                .whitespace_normal()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .debug_selector(move || format!("monitor.ctr.stats.{stats_cid}"))
                                .child(parts.join(" · ")),
                        );
                    }

                    if !port_mappings.is_empty() {
                        let ports_cid = cid.clone();
                        let mut ports_box = div()
                            .flex()
                            .flex_col()
                            .gap(metrics.scale(spacing::HAIRLINE))
                            .debug_selector(move || format!("monitor.ctr.ports.{ports_cid}"));
                        for (p_idx, mapping) in port_mappings.iter().enumerate() {
                            let label = match (&mapping.host_ip, mapping.host_port) {
                                (Some(ip), Some(hp)) => format!(
                                    "{ip}:{hp} → {}/{}",
                                    mapping.container_port, mapping.protocol
                                ),
                                (None, Some(hp)) => {
                                    format!(
                                        "{hp} → {}/{}",
                                        mapping.container_port, mapping.protocol
                                    )
                                }
                                (_, None) => {
                                    format!("{}/{}", mapping.container_port, mapping.protocol)
                                }
                            };
                            let mut prow = div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(crate::app::terminal::monospace_family())
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_MUTED))
                                        .child(label),
                                );
                            if kind == MonitorSourceKind::Ssh
                                && let Some((target_host, target_port)) = mapping.forward_target()
                            {
                                let fwd_cid = cid.clone();
                                let hint = cname.clone();
                                prow = prow.child(
                                    self.monitor_stop(
                                        components::compact_button(
                                            wb.monitor_forward_port,
                                            Variant::Secondary,
                                            metrics,
                                        )
                                        .id(
                                            SharedString::from(format!(
                                                "monitor.ctr.port.forward.{cid}.{p_idx}"
                                            )),
                                        ),
                                    )
                                    .debug_selector(move || {
                                        format!("monitor.ctr.port.forward.{fwd_cid}.{target_port}")
                                    })
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.open_forward_prefilled(
                                                session_id,
                                                &target_host,
                                                target_port,
                                                Some(&hint),
                                                cx,
                                            );
                                        },
                                    )),
                                );
                            }
                            ports_box = ports_box.child(prow);
                        }
                        card = card.child(ports_box);
                    } else if !item.ports.is_empty() {
                        card = card.child(monitor_detail_line(item.ports.clone(), metrics));
                    }

                    if let Some(mounts) = mounts
                        && !mounts.is_empty()
                    {
                        let mounts_cid = cid.clone();
                        let summary = mounts
                            .iter()
                            .take(3)
                            .map(|m| {
                                let mode = if m.read_only == Some(true) {
                                    " (ro)"
                                } else {
                                    ""
                                };
                                format!("{} → {}{mode}", m.source, m.destination)
                            })
                            .collect::<Vec<_>>()
                            .join(" · ");
                        card = card.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(move || format!("monitor.ctr.mounts.{mounts_cid}"))
                                .child(format!("{}: {summary}", wb.monitor_container_mounts_label)),
                        );
                    }

                    cards.push(card.child(actions));
                }
            }
            ContainerSubTab::Images => {
                let items = st.filtered_images();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for img in items {
                    let reference = format!("{}:{}", img.repository, img.tag);
                    let img_id = img.id.clone();
                    let ref_clone = reference.clone();
                    let mut remove_btn =
                        components::compact_button(ux.action_remove, Variant::Danger, metrics)
                            .id(SharedString::from(format!("monitor.img.remove.{img_id}")));
                    if can_act {
                        remove_btn = self.monitor_stop(remove_btn).on_click(cx.listener(
                            move |view, _, _, cx| {
                                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                                st.pending_confirm = Some(MonitorConfirm::ImageRemove {
                                    engine,
                                    privilege: active_priv,
                                    id: img_id.clone(),
                                    reference: ref_clone.clone(),
                                });
                                cx.notify();
                            },
                        ));
                    } else {
                        remove_btn = remove_btn.opacity(0.45).cursor_default();
                    }
                    cards.push(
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
                            .child(monitor_detail_line(
                                format!("{} · {} · {}", img.id, img.size, img.created),
                                metrics,
                            )),
                    );
                }
            }
            ContainerSubTab::Networks => {
                let items = st.filtered_networks();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for net in items {
                    cards.push(
                        monitor_card(metrics)
                            .child(monitor_title_line(net.name.clone(), metrics))
                            .child(monitor_detail_line(
                                format!("{} · {} · {}", net.driver, net.scope, net.id),
                                metrics,
                            )),
                    );
                }
            }
            ContainerSubTab::Volumes => {
                let items = st.filtered_volumes();
                if items.is_empty() {
                    list = list.child(monitor_empty_row(ux.container_empty, metrics));
                }
                for vol in items {
                    cards.push(
                        monitor_card(metrics)
                            .child(monitor_title_line(vol.name.clone(), metrics))
                            .child(monitor_detail_line(
                                format!("{} · {}", vol.driver, vol.mountpoint),
                                metrics,
                            )),
                    );
                }
            }
        }

        root.child(list.children(monitor_card_rows(cards, two_columns, metrics)))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_engine_chip(
        &self,
        session_id: SessionId,
        pref: ContainerEnginePreference,
        label: &'static str,
        active: bool,
        selector: &'static str,
        compact: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let chip = if compact {
            monitor_compact_chip(selector, label, active, metrics)
        } else {
            monitor_chip(selector, label, active, metrics)
        };
        self.monitor_stop(chip)
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                if st.engine_pref != pref {
                    st.engine_pref = pref;
                    st.retry();
                    view.monitor_sync_polling(true, cx);
                    cx.notify();
                }
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_priv_chip(
        &self,
        session_id: SessionId,
        privilege: ContainerPrivilege,
        label: &'static str,
        active: bool,
        selector: &'static str,
        compact: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let chip = if compact {
            monitor_compact_chip(selector, label, active, metrics)
        } else {
            monitor_chip(selector, label, active, metrics)
        };
        self.monitor_stop(chip)
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                if st.privilege != privilege {
                    st.privilege = privilege;
                    st.retry();
                    view.monitor_sync_polling(true, cx);
                    cx.notify();
                }
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_service_priv_chip(
        &self,
        session_id: SessionId,
        privilege: ServicePrivilege,
        label: &'static str,
        active: bool,
        selector: &'static str,
        compact: bool,
        metrics: Metrics,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let chip = if compact {
            monitor_compact_chip(selector, label, active, metrics)
        } else {
            monitor_chip(selector, label, active, metrics)
        };
        self.monitor_stop(chip)
            .on_click(cx.listener(move |view, _, _, cx| {
                let st = view.monitor.ensure(session_id, &view.monitor_prefs);
                if st.service_privilege != privilege {
                    st.service_privilege = privilege;
                    cx.notify();
                }
            }))
    }

    // -----------------------------------------------------------------------
    // Capture fixtures (ui-capture)
    // -----------------------------------------------------------------------

    /// Opens the Monitor beside the active display-only terminal on `tab`, holding a fixed
    /// resource snapshot and process list. Polling is frozen so nothing of this machine is
    /// sampled into the shot (ADR-3).
    #[cfg(feature = "ui-capture")]
    pub fn capture_monitor_state(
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
        let (snapshot, processes) = capture_monitor_fixture(now_unix_ms());
        let state = self.monitor.ensure(id, &self.monitor_prefs);
        state.select_tab(tab);
        state.apply_resource_snapshot(snapshot);
        state.apply_processes(processes);
        state.selected_pid = Some(4242);
        if fullscreen {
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
    pub fn monitor_process_action_count_for_test(&self) -> usize {
        self.monitor.process_action_count
    }

    #[cfg(test)]
    pub fn monitor_service_action_log_for_test(
        &self,
    ) -> Vec<(ServiceManagerKind, String, ServiceAction, ServicePrivilege)> {
        self.monitor.service_action_log.clone()
    }

    #[cfg(test)]
    pub fn set_monitor_service_action_mock_for_test(
        &mut self,
        result: Option<Result<(), MonitorError>>,
    ) {
        self.monitor.service_action_mock_result = result;
    }

    #[cfg(test)]
    pub fn monitor_local_launches_for_test(&self) -> Vec<shellune_core::LocalShell> {
        self.monitor.local_launches.clone()
    }

    #[cfg(test)]
    pub fn monitor_prefs_for_test(&self) -> &crate::app::monitor::MonitorPrefs {
        &self.monitor_prefs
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
    pub fn monitor_source_kind_for_test(&self, id: SessionId) -> Option<MonitorSourceKind> {
        self.monitor_source_kind(id)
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

    #[cfg(test)]
    pub fn monitor_window_activation_for_test(&mut self, active: bool, cx: &mut Context<Self>) {
        self.monitor_on_window_activation(active, cx);
    }

    #[cfg(test)]
    pub fn set_monitor_status_pill_for_test(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_monitor_status_pill_enabled(enabled, cx);
    }

    #[cfg(test)]
    pub fn monitor_telemetry_pill_active_for_test(&self) -> bool {
        self.monitor_telemetry_pill_active()
    }

    #[cfg(test)]
    pub fn monitor_background_keepalive_active_for_test(&self) -> bool {
        self.monitor_background_keepalive_active()
    }

    #[cfg(test)]
    pub fn monitor_ai_context_chips_for_test(&self) -> Vec<shellune_ai::ContextChip> {
        self.ai_panel.context.chips().to_vec()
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
        swap: Some(SwapUsage {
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

/// What a dropdown row does when picked.
type MenuPick = Box<dyn Fn(&mut ShelluneView, &mut Context<ShelluneView>)>;

/// One container command run against the session's engine.
enum ContainerOp {
    Action(ContainerAction, String),
    RemoveImage(String),
}

/// The header's status: refreshing, paused, waiting, or stopped with the reason (R3).
fn monitor_status(
    state: &SessionMonitorState,
    connected: bool,
    ux: &MonitorUxStrings,
) -> (Tone, String) {
    let stopped = |reason: &str| copy::fill(ux.status_stopped, &[("reason", reason)]);
    if !connected {
        return (Tone::Danger, stopped(ux.reason_disconnected));
    }
    if state.paused {
        return (Tone::Neutral, ux.status_paused.to_owned());
    }
    if state.polling_stopped {
        let reason = match state.last_error.as_ref() {
            Some(MonitorFailure::Unsupported(_)) => ux.reason_unsupported,
            Some(MonitorFailure::EngineNotFound(_)) => ux.reason_engine_missing,
            Some(MonitorFailure::DaemonUnavailable { .. }) => ux.reason_daemon,
            Some(MonitorFailure::PermissionDenied { .. }) => ux.reason_permission,
            Some(MonitorFailure::Transient(_)) => ux.reason_errors,
            None => {
                if (state.active_tab == MonitorTab::Ports && state.ports.is_unavailable())
                    || (state.active_tab == MonitorTab::Services && state.services.is_unavailable())
                {
                    ux.reason_unsupported
                } else {
                    ux.reason_errors
                }
            }
        };
        return (Tone::Warning, stopped(reason));
    }
    if state.last_updated_ms.is_none() {
        return (Tone::Neutral, ux.status_waiting.to_owned());
    }
    (Tone::Positive, ux.status_live.to_owned())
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
    div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .max_w_full()
        .min_w_0()
        .gap(metrics.scale(spacing::HAIRLINE))
        .h(metrics.hit_target())
        .px(metrics.scale(spacing::TIGHT))
        .rounded(px(radius::SMALL))
        .border_1()
        .border_color(theme::swatch(if open {
            palette::ACCENT
        } else {
            palette::BORDER
        }))
        .bg(theme::swatch(palette::CANVAS))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .cursor_pointer()
        .hover(|s| s.text_color(theme::swatch(palette::TEXT_PRIMARY)))
        .child(div().min_w_0().truncate().child(label))
        .child(icons::icon(
            if open {
                Icon::ChevronUp
            } else {
                Icon::ChevronDown
            },
            metrics.small_icon_size(),
            theme::swatch(palette::TEXT_MUTED),
        ))
}

fn monitor_chip(
    selector: &'static str,
    label: &'static str,
    active: bool,
    metrics: Metrics,
) -> Stateful<Div> {
    monitor_chip_with_px(
        selector,
        label,
        active,
        metrics.space(spacing::TIGHT),
        metrics,
    )
}

fn monitor_compact_chip(
    selector: &'static str,
    label: &'static str,
    active: bool,
    metrics: Metrics,
) -> Stateful<Div> {
    monitor_chip_with_px(
        selector,
        label,
        active,
        metrics.space(spacing::HAIRLINE),
        metrics,
    )
}

fn monitor_chip_with_px(
    selector: &'static str,
    label: &'static str,
    active: bool,
    pad_x: Pixels,
    metrics: Metrics,
) -> Stateful<Div> {
    div()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .min_h(metrics.hit_target())
        .flex()
        .items_center()
        .px(pad_x)
        .rounded(metrics.radius_small())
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
        .child(label)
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

/// `cards` one under another, or two to a row when there is room (R8).
fn monitor_card_rows(cards: Vec<Div>, two_columns: bool, metrics: Metrics) -> Vec<Div> {
    if !two_columns {
        return cards;
    }
    let mut rows = Vec::with_capacity(cards.len().div_ceil(2));
    let mut cards = cards.into_iter();
    while let Some(left) = cards.next() {
        let right = cards.next().unwrap_or_else(div);
        rows.push(
            div()
                .flex()
                .flex_none()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::TIGHT))
                .child(left.flex_1().min_w_0())
                .child(right.flex_1().min_w_0()),
        );
    }
    rows
}

fn monitor_card(metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(metrics.scale(spacing::HAIRLINE))
        .p(metrics.scale(spacing::SNUG))
        .rounded(px(radius::MEDIUM))
        .border_1()
        .border_color(theme::swatch(palette::BORDER))
        .bg(theme::swatch(palette::CANVAS))
}

fn monitor_card_header(label: &str, value: String, metrics: Metrics) -> Div {
    monitor_card_header_colored(label, value, theme::swatch(palette::TEXT_PRIMARY), metrics)
}

fn monitor_card_header_colored(
    label: &str,
    value: String,
    value_color: gpui::Rgba,
    metrics: Metrics,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.scale(spacing::TIGHT))
        .child(
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(label.to_owned()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::SEMIBOLD)
                .font_family(crate::app::terminal::monospace_family())
                .text_color(value_color)
                .child(value),
        )
}

/// A usage header whose value says "High" in words, not only in colour, at or above
/// [`MONITOR_HIGH_USAGE_PERCENT`] (R3), and tints amber at or above
/// [`MONITOR_WARNING_USAGE_PERCENT`].
fn monitor_usage_header(
    label: &str,
    percent: Option<f32>,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let high = percent.is_some_and(|p| p >= MONITOR_HIGH_USAGE_PERCENT);
    let elevated = !high && percent.is_some_and(|p| p >= MONITOR_WARNING_USAGE_PERCENT);
    let value = format_percent(percent, ux.metric_unavailable);
    let value = if high {
        format!("▲ {} · {value}", ux.high_usage)
    } else {
        value
    };
    let color = if high {
        theme::swatch(palette::DANGER)
    } else if elevated {
        theme::swatch(palette::WARNING)
    } else {
        theme::swatch(palette::TEXT_PRIMARY)
    };
    monitor_card_header_colored(label, value, color, metrics)
}

fn monitor_legend_kv_row(key: &str, value: String, dot_color: gpui::Rgba, metrics: Metrics) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(metrics.scale(spacing::TIGHT))
        .text_size(metrics.caption_size())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(metrics.scale(spacing::HAIRLINE))
                .child(
                    div()
                        .flex_none()
                        .size(metrics.scale(STATUS_DOT_SIZE))
                        .rounded_full()
                        .bg(dot_color),
                )
                .child(
                    div()
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(key.to_owned()),
                ),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_right()
                .font_family(crate::app::terminal::monospace_family())
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(value),
        )
}

fn monitor_service_state_tag(state: ServiceState, sub_state: &str, metrics: Metrics) -> Div {
    let (bg, text) = match state {
        ServiceState::Active => (palette::POSITIVE_TINT, palette::POSITIVE),
        ServiceState::Failed => (palette::DANGER_TINT, palette::DANGER),
        ServiceState::Activating | ServiceState::Deactivating => {
            (palette::WARNING_TINT, palette::WARNING)
        }
        ServiceState::Inactive | ServiceState::Other => {
            (palette::SURFACE_HOVER, palette::TEXT_MUTED)
        }
    };
    let label = if sub_state.trim().is_empty() {
        state.label().to_owned()
    } else {
        format!("{} ({sub_state})", state.label())
    };
    div()
        .flex_none()
        .px(metrics.scale(spacing::TIGHT))
        .py(metrics.scale(spacing::HAIRLINE))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(bg))
        .text_size(metrics.caption_size())
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::swatch(text))
        .child(label)
}

fn monitor_container_state_tag(state: &str, metrics: Metrics) -> Div {
    let lower = state.trim().to_ascii_lowercase();
    let (bg, text) = if lower == "running" {
        (palette::POSITIVE_TINT, palette::POSITIVE)
    } else if lower == "paused" || lower == "restarting" || lower == "created" {
        (palette::WARNING_TINT, palette::WARNING)
    } else if lower == "dead" || lower == "removing" {
        (palette::DANGER_TINT, palette::DANGER)
    } else {
        (palette::SURFACE_HOVER, palette::TEXT_MUTED)
    };
    div()
        .flex_none()
        .px(metrics.scale(spacing::TIGHT))
        .py(metrics.scale(spacing::HAIRLINE))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(bg))
        .text_size(metrics.caption_size())
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::swatch(text))
        .child(state.to_owned())
}

fn monitor_kv_row(key: &str, value: String, metrics: Metrics) -> Div {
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
                .child(key.to_owned()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_right()
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(value),
        )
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

fn monitor_progress_bar(percent: f32, fill: gpui::Rgba, metrics: Metrics) -> Div {
    let clamped = percent.clamp(0.0, 100.0);
    let fill = usage_fill(percent, fill);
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

fn monitor_memory_progress_bar(memory: MemoryUsage, metrics: Metrics) -> Div {
    let used_pct = memory.usage_percent.clamp(0.0, 100.0);
    let fill = usage_fill(memory.usage_percent, theme::swatch(palette::POSITIVE));
    let cached_pct = memory
        .cached_bytes
        .filter(|_| memory.total_bytes > 0)
        .map(|cached| ((cached as f64 / memory.total_bytes as f64) * 100.0) as f32)
        .unwrap_or(0.0)
        .clamp(0.0, (100.0 - used_pct).max(0.0));
    div()
        .flex()
        .w_full()
        .h(metrics.scale(MONITOR_PROGRESS_BAR_HEIGHT))
        .rounded(px(radius::SMALL))
        .bg(theme::swatch(palette::SURFACE_HOVER))
        .overflow_hidden()
        .child(div().h_full().w(gpui::relative(used_pct / 100.0)).bg(fill))
        .when(cached_pct > 0.5, |bar| {
            bar.child(
                div()
                    .h_full()
                    .w(gpui::relative(cached_pct / 100.0))
                    .bg(theme::faded(theme::swatch(palette::ACCENT), 0.35)),
            )
        })
}

fn monitor_disconnected_card(ux: &MonitorUxStrings, metrics: Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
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

/// Host identity as a key-value grid; the load average is labelled 1/5/15 and, where the
/// platform has none (Windows), says "Not applicable" instead of 0 (R2, R3).
fn monitor_host_card(
    host: &HostSystemInfo,
    load_not_applicable: bool,
    locale: copy::Locale,
    ux: &MonitorUxStrings,
    metrics: Metrics,
) -> Div {
    let missing = || ux.metric_unavailable.to_owned();
    let mut card = monitor_card(metrics).debug_selector(|| "monitor.host.details".to_owned());
    let kernel = match (host.kernel.as_ref(), host.arch.as_ref()) {
        (Some(kernel), Some(arch)) => format!("{kernel} ({arch})"),
        (Some(kernel), None) => kernel.clone(),
        (None, Some(arch)) => arch.clone(),
        (None, None) => missing(),
    };
    let load = if load_not_applicable {
        ux.load_not_applicable.to_owned()
    } else {
        host.load_avg.map_or_else(missing, |load| {
            let base = format!("{:.2} / {:.2} / {:.2}", load[0], load[1], load[2]);
            match host.cpu_cores {
                Some(cores) => format!(
                    "{base} · {}",
                    copy::fill(ux.cores_unit, &[("count", &cores.to_string())])
                ),
                None => base,
            }
        })
    };
    let pairs: [(&str, String); 4] = [
        (ux.os_label, host.os_name.clone().unwrap_or_else(missing)),
        (
            if host.kernel.is_some() {
                ux.kernel_label
            } else {
                ux.arch_label
            },
            kernel,
        ),
        (
            ux.uptime_label,
            host.uptime_secs
                .map_or_else(missing, |secs| format_uptime(secs, locale)),
        ),
        (ux.load_label, load),
    ];
    for (key, value) in pairs {
        card = card.child(monitor_kv_row(key, value, metrics));
    }
    card
}

const MONITOR_SPARKLINE_HEIGHT: f32 = 72.0;
const MONITOR_INLINE_SPARKLINE_HEIGHT: f32 = 48.0;
const MONITOR_SPARKLINE_GRID_STROKE: f32 = 1.0;
const MONITOR_SPARKLINE_LINE_STROKE: f32 = 1.75;
const MONITOR_SPARKLINE_DOT_STROKE: f32 = 2.5;
const MONITOR_SPARKLINE_DOT_HALF: f32 = 1.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// The disk bar is no longer amber at every value: like the others it is calm until
    /// 75 %, amber from there and red from 90 % (R7).
    #[test]
    fn a_usage_bar_changes_colour_at_the_thresholds() {
        let calm = theme::swatch(palette::ACCENT);
        assert_eq!(usage_fill(61.6, calm), calm);
        assert_eq!(usage_fill(74.9, calm), calm);
        assert_eq!(usage_fill(75.0, calm), theme::swatch(palette::WARNING));
        assert_eq!(usage_fill(89.9, calm), theme::swatch(palette::WARNING));
        assert_eq!(usage_fill(90.0, calm), theme::swatch(palette::DANGER));
    }
}
