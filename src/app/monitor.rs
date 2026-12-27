//! Render-independent state and pure logic for on-demand SSH remote monitoring (R1, R2).
//!
//! Each SSH session keeps its own [`SessionMonitorState`] keyed by [`SessionId`]:
//! resource trend history, process filter/sort state, container engine/privilege choices,
//! and cancellation handles for in-flight non-interactive probes. Nothing here touches GPUI
//! layout or starts network I/O on its own; `src/app/view/monitor.rs` drives polling and
//! rendering on top of this model.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{Pixels, Point, ScrollHandle};
use shellune_core::SessionId;
use shellune_core::monitor::{
    ContainerLiveStats, ContainerMountSummary, ContainerRuntimeDetails, CpuCoreUsage, DiskIoRate,
    ExtendedResourceSample, ExtendedResourceSnapshot, MonitorModuleStatus, MonitorTimeWindow,
    NetworkPortEntry, ProcessAction, ProcessTreeRow, ServiceAction, ServiceManagerKind,
    ServicePrivilege, ServiceState, SystemServiceEntry, SystemServiceOverview, TrendSeriesF32,
    TrendSeriesF64, build_process_tree,
};
use shellune_ssh::Cancel;
#[cfg(test)]
use shellune_ssh::monitor::RawResourceSample;
use shellune_ssh::monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerImage, ContainerInfo,
    ContainerNetwork, ContainerOverview, ContainerPrivilege, ContainerVolume, DiskMountUsage,
    MonitorError, NetInterfaceRate, ProcessEntry, ResourceSampler, ResourceSnapshot,
};
use shellune_storage::{
    DEFAULT_MONITOR_INTERVAL_SECS, MAX_MONITOR_INTERVAL_SECS, MIN_MONITOR_INTERVAL_SECS,
    Preferences,
};
use shellune_terminal::LocalMonitor;

use crate::app::copy::Locale;
use crate::app::theme::Tone;

mod ports;
pub use ports::{PortKey, PortList, PortScope, port_key};

/// Number of consecutive transient probe failures before polling stops automatically (R1).
pub const MAX_CONSECUTIVE_FAILURES: u8 = 3;

/// Most process rows the Processes tab draws at once; the rest are reachable by filtering (R3).
pub const MAX_PROCESS_ROWS: usize = 200;

/// Host diagnostics can combine two on-demand probes taken within this window.
/// At longer refresh intervals allow two cycles so switching tabs is practical.
const DIAGNOSTIC_WINDOW_MS: u64 = 30_000;

const DIAGNOSTIC_PROCESS_LIMIT: usize = 5;

/// Where a monitored session's samples come from (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorSourceKind {
    /// A remote host probed over the session's SSH transport.
    Ssh,
    /// The machine Shellune runs on, behind a local terminal tab.
    Local,
}

/// Device-local SSH remote monitoring preferences (R1, R2).
///
/// Each field is stored as an `Option` matching [`Preferences`] so untouched files keep
/// absent fields out of JSON while explicit user changes persist across restarts without
/// entering cloud sync.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonitorPrefs {
    /// Master switch (`None` = `true`).
    pub enabled: Option<bool>,
    /// Resources tab toggle (`None` = `true`).
    pub resources_enabled: Option<bool>,
    /// Processes tab toggle (`None` = `true`).
    pub processes_enabled: Option<bool>,
    /// Ports tab toggle (`None` = `true`, R9).
    pub ports_enabled: Option<bool>,
    /// Containers tab toggle (`None` = `true`).
    pub containers_enabled: Option<bool>,
    /// Services tab toggle (`None` = `true`, R9).
    pub services_enabled: Option<bool>,
    /// Polling interval in seconds (`None` = `3`, clamped to `1..=60`).
    pub interval_secs: Option<u16>,
    /// Bottom-bar live telemetry pill toggle (`None` = `true`, R8).
    pub status_pill: Option<bool>,
}

impl MonitorPrefs {
    /// Loads monitor preferences from saved [`Preferences`].
    #[must_use]
    pub fn from_preferences(saved: &Preferences) -> Self {
        Self {
            enabled: saved.monitor_enabled,
            resources_enabled: saved.monitor_resources_enabled,
            processes_enabled: saved.monitor_processes_enabled,
            ports_enabled: saved.monitor_ports_enabled,
            containers_enabled: saved.monitor_containers_enabled,
            services_enabled: saved.monitor_services_enabled,
            interval_secs: saved.monitor_interval_secs,
            status_pill: saved.monitor_status_pill,
        }
    }

    /// Whether the bottom-bar live telemetry status pill is enabled (R8).
    #[must_use]
    pub fn status_pill_enabled(&self) -> bool {
        self.status_pill.unwrap_or(true)
    }

    /// Whether the master switch is on.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(true)
    }

    /// Whether the Resources sub-tab is enabled.
    #[must_use]
    pub fn resources_enabled(&self) -> bool {
        self.resources_enabled.unwrap_or(true)
    }

    /// Whether the Processes sub-tab is enabled.
    #[must_use]
    pub fn processes_enabled(&self) -> bool {
        self.processes_enabled.unwrap_or(true)
    }

    /// Whether the Ports sub-tab is enabled (R9).
    #[must_use]
    pub fn ports_enabled(&self) -> bool {
        self.ports_enabled.unwrap_or(true)
    }

    /// Whether the Containers sub-tab is enabled.
    #[must_use]
    pub fn containers_enabled(&self) -> bool {
        self.containers_enabled.unwrap_or(true)
    }

    /// Whether the Services sub-tab is enabled (R9).
    #[must_use]
    pub fn services_enabled(&self) -> bool {
        self.services_enabled.unwrap_or(true)
    }

    /// Whether remote monitoring has at least one active sub-module.
    #[must_use]
    pub fn any_enabled(&self) -> bool {
        self.is_enabled()
            && (self.resources_enabled()
                || self.processes_enabled()
                || self.ports_enabled()
                || self.containers_enabled()
                || self.services_enabled())
    }

    /// Whether `tab` is currently enabled (master switch AND tab switch both on).
    #[must_use]
    pub fn is_tab_enabled(&self, tab: MonitorTab) -> bool {
        if !self.is_enabled() {
            return false;
        }
        match tab {
            MonitorTab::Resources => self.resources_enabled(),
            MonitorTab::Processes => self.processes_enabled(),
            MonitorTab::Ports => self.ports_enabled(),
            MonitorTab::Containers => self.containers_enabled(),
            MonitorTab::Services => self.services_enabled(),
        }
    }

    /// Returns all currently enabled sub-tabs in display order.
    #[must_use]
    pub fn enabled_tabs(&self) -> Vec<MonitorTab> {
        MonitorTab::ALL
            .into_iter()
            .filter(|tab| self.is_tab_enabled(*tab))
            .collect()
    }

    /// First enabled sub-tab, or `None` when monitoring is fully disabled.
    #[must_use]
    pub fn first_enabled_tab(&self) -> Option<MonitorTab> {
        MonitorTab::ALL
            .into_iter()
            .find(|tab| self.is_tab_enabled(*tab))
    }

    /// Effective polling interval in seconds, clamped to `1..=60`.
    #[must_use]
    pub fn interval_secs(&self) -> u16 {
        self.interval_secs
            .unwrap_or(DEFAULT_MONITOR_INTERVAL_SECS)
            .clamp(MIN_MONITOR_INTERVAL_SECS, MAX_MONITOR_INTERVAL_SECS)
    }

    /// Updates polling interval in seconds, clamped to `1..=60`.
    pub fn set_interval_secs(&mut self, secs: u16) {
        self.interval_secs = Some(secs.clamp(MIN_MONITOR_INTERVAL_SECS, MAX_MONITOR_INTERVAL_SECS));
    }
}

/// Top-level sub-tabs inside the remote Monitor side panel (R1, R2, R9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorTab {
    /// System metrics overview and interactive history trend charts (R1, R8, R9).
    #[default]
    Resources,
    /// Process table/tree, search, sort, inspection, and signals (R2, R9).
    Processes,
    /// Listening TCP/UDP ports and network sockets (R9, R10).
    Ports,
    /// Docker / Podman containers, live stats, images, networks, and volumes (R2, R9, R10).
    Containers,
    /// System services (`systemd`, `launchd`, Windows SCM) (R9, R10).
    Services,
}

impl MonitorTab {
    /// All sub-tabs in display order.
    pub const ALL: [Self; 5] = [
        Self::Resources,
        Self::Processes,
        Self::Ports,
        Self::Containers,
        Self::Services,
    ];

    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Resources => "resources",
            Self::Processes => "processes",
            Self::Ports => "ports",
            Self::Containers => "containers",
            Self::Services => "services",
        }
    }
}

/// Display mode for the Processes tab: flat sortable table or parent-child tree (R9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessViewMode {
    #[default]
    Table,
    Tree,
}

impl ProcessViewMode {
    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Tree => "tree",
        }
    }
}

/// Status filter pills on the System Services tab (R9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceFilterState {
    #[default]
    All,
    Active,
    Failed,
}

impl ServiceFilterState {
    /// All filter pills in display order.
    pub const ALL: [Self; 3] = [Self::All, Self::Active, Self::Failed];

    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Failed => "failed",
        }
    }

    /// Whether `state` matches this filter.
    #[must_use]
    pub const fn matches(self, state: ServiceState) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(state, ServiceState::Active | ServiceState::Activating),
            Self::Failed => matches!(state, ServiceState::Failed),
        }
    }
}

/// Identifies one interactive resource trend chart for pointer hover state (R8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorChartKind {
    Cpu,
    Memory,
    Disk,
    DiskIo,
    Network,
}

impl MonitorChartKind {
    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::DiskIo => "disk_io",
            Self::Network => "network",
        }
    }
}

/// A scroll offset that differs by less than this has not been moved.
const SCROLL_TOLERANCE: f32 = 0.5;

/// How far one monitor list is scrolled, beside the terminal and in full screen (R8).
///
/// The full screen is wider and taller, so the same list can scroll less there and its
/// offset is clamped. Each surface therefore has its own handle: going back without
/// having scrolled returns to the exact place, and a scroll made in full screen is
/// carried along.
#[derive(Debug, Default)]
pub struct MonitorScroll {
    side: ScrollHandle,
    full: ScrollHandle,
    entered_at: Point<Pixels>,
}

impl MonitorScroll {
    /// The handle of the surface being drawn.
    #[must_use]
    pub fn handle(&self, fullscreen: bool) -> &ScrollHandle {
        if fullscreen { &self.full } else { &self.side }
    }

    fn enter_fullscreen(&mut self) {
        self.entered_at = self.side.offset();
        self.full.set_offset(self.entered_at);
    }

    fn leave_fullscreen(&mut self) {
        let left_at = self.full.offset();
        // Offsets grow downwards into the negative: this is where the clamp alone put it.
        let clamped = self.entered_at.y.max(-self.full.max_offset().height);
        if f32::from(left_at.y - clamped).abs() > SCROLL_TOLERANCE {
            self.side.set_offset(left_at);
        }
    }
}

/// Sort column for the remote process table (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessSortKey {
    #[default]
    Cpu,
    Mem,
    Rss,
    User,
    Pid,
    Name,
}

impl ProcessSortKey {
    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Mem => "mem",
            Self::Rss => "rss",
            Self::User => "user",
            Self::Pid => "pid",
            Self::Name => "name",
        }
    }
}

/// Quick filter preset chips on the Processes tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessFilterPreset {
    #[default]
    All,
    Running,
    HighCpu,
}

impl ProcessFilterPreset {
    /// All presets in display order.
    pub const ALL: [Self; 3] = [Self::All, Self::Running, Self::HighCpu];

    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Running => "running",
            Self::HighCpu => "high_cpu",
        }
    }
}

/// Category switch inside the Containers tab (R2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContainerSubTab {
    #[default]
    Containers,
    Images,
    Networks,
    Volumes,
}

impl ContainerSubTab {
    /// All container views in order.
    pub const ALL: [Self; 4] = [
        Self::Containers,
        Self::Images,
        Self::Networks,
        Self::Volumes,
    ];

    /// Stable selector suffix.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Containers => "containers",
            Self::Images => "images",
            Self::Networks => "networks",
            Self::Volumes => "volumes",
        }
    }
}

/// Destructive remote monitor operation waiting for explicit user confirmation (R2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorConfirm {
    /// Apply a destructive or sensitive process action (`KILL`, End process, or any
    /// action on Shellune itself or a system-critical process) to `pid` (R2).
    Process {
        pid: u32,
        /// Short process name shown in the confirmation.
        name: String,
        /// Full command line shown in the confirmation.
        command: String,
        action: ProcessAction,
        /// Whether the target is Shellune itself, PID 0/1, or a system-critical process.
        sensitive: bool,
    },
    /// Force-stop (`kill`) or remove (`rm -f`) a container.
    ContainerAction {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        action: ContainerAction,
        id: String,
        name: String,
    },
    /// Remove a container image (`rmi`).
    ImageRemove {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        id: String,
        reference: String,
    },
    /// Start, stop, restart, or reload a system service (R8).
    ServiceAction {
        manager: ServiceManagerKind,
        privilege: ServicePrivilege,
        action: ServiceAction,
        name: String,
    },
}

/// Classified probe error kept in [`SessionMonitorState`] for localized UI display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorFailure {
    /// Host does not expose compatible Linux/POSIX probes.
    Unsupported(String),
    /// Docker/Podman not installed.
    EngineNotFound(ContainerEnginePreference),
    /// Container CLI permission denied under the chosen privilege mode.
    PermissionDenied {
        engine: ContainerEngine,
        privilege: ContainerPrivilege,
        detail: String,
    },
    /// Container daemon unreachable.
    DaemonUnavailable {
        engine: ContainerEngine,
        detail: String,
    },
    /// Transport timeout, channel error, or command failure.
    Transient(String),
}

impl MonitorFailure {
    /// Converts a [`MonitorError`] from `shellune-ssh` into a UI classification.
    #[must_use]
    pub fn from_error(error: &MonitorError) -> Self {
        match error {
            MonitorError::Unsupported(detail) => Self::Unsupported(detail.clone()),
            MonitorError::EngineNotFound { preference } => Self::EngineNotFound(*preference),
            MonitorError::PermissionDenied {
                engine,
                privilege,
                detail,
            } => Self::PermissionDenied {
                engine: *engine,
                privilege: *privilege,
                detail: detail.clone(),
            },
            MonitorError::DaemonUnavailable { engine, detail } => Self::DaemonUnavailable {
                engine: *engine,
                detail: detail.clone(),
            },
            MonitorError::Exec(exec) => Self::Transient(exec.to_string()),
            MonitorError::CommandFailed { detail } => Self::Transient(detail.clone()),
            MonitorError::InvalidArgument(reason) => Self::Transient(reason.clone()),
        }
    }

    /// Whether this failure represents a deterministic host capability or permission
    /// absence that should immediately stop error-spamming auto-polling (R1, R2).
    #[must_use]
    pub fn stops_polling_immediately(&self) -> bool {
        matches!(
            self,
            Self::Unsupported(_)
                | Self::EngineNotFound(_)
                | Self::PermissionDenied { .. }
                | Self::DaemonUnavailable { .. }
        )
    }
}

/// Which inline dropdown of the monitor panel is open (R3, R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorDropdown {
    /// The time range and refresh interval in the toolbar.
    Interval,
    /// The disk mount picker on the Resources tab.
    DiskMount,
    /// The block-device disk I/O picker on the Resources tab (R9).
    DiskIoDevice,
    /// The network interface picker on the Resources tab.
    NetIface,
    /// The "Send signal" / process action menu of the selected process row.
    ProcessActions,
}

/// The exact rows shown and visited by the keyboard, with matching and capped
/// counts computed before pinning a selection beyond the visible limit.
pub struct ProcessList<'a> {
    pub rows: Vec<(Option<ProcessTreeRow>, &'a ProcessEntry)>,
    pub matched: usize,
    pub before_cap: usize,
}

/// Per-SSH-session monitoring state (R1, R2).
#[derive(Debug, Default)]
pub struct SessionMonitorState {
    /// Active sub-tab in the monitor panel.
    pub active_tab: MonitorTab,
    /// User-toggled pause switch.
    pub paused: bool,
    /// Consecutive failures on the active sub-tab.
    pub consecutive_failures: u8,
    /// Whether automatic polling has been halted (consecutive failures or unsupported).
    pub polling_stopped: bool,
    /// Most recent probe failure for the active sub-tab.
    pub last_error: Option<MonitorFailure>,
    /// Whether a probe is currently in flight.
    pub in_flight: bool,
    /// Monotonic token incremented whenever in-flight probes must be invalidated.
    pub generation: u64,
    /// Actions outlive individual probes and tab changes, but never a reconnect.
    pub connection_generation: u64,
    /// Cancellation token for the active in-flight probe, if any.
    pub cancel: Option<Cancel>,
    /// Unix milliseconds of the last successful probe on any sub-tab (R3 "last updated").
    pub last_updated_ms: Option<u64>,
    /// Resource probes may run in the background while the foreground module is idle.
    samples: [Option<u64>; MonitorTab::ALL.len()],
    /// Samples from before a reconnect stay readable, but cannot be combined with new data.
    prior_connection: [bool; MonitorTab::ALL.len()],
    /// Inline dropdown currently expanded, if any (R3).
    pub open_dropdown: Option<MonitorDropdown>,

    // --- Resources (R1, R8, R9) ---
    /// Whether the host facts at the end of the page are unfolded (R7).
    pub host_expanded: bool,
    /// Selected chart history time window (`1m` / `5m` / `15m`, R8).
    pub time_window: MonitorTimeWindow,
    /// Currently hovered `(chart, sample_index)` for crosshair + tooltip readout (R8).
    pub chart_hover: Option<(MonitorChartKind, usize)>,
    /// What the user folded or unfolded, by [`MonitorChartKind`]. An untouched section
    /// is a summary beside the terminal and whole in full screen (R7).
    section_open: [Option<bool>; 5],
    /// Whether the per-core bars are shown in the CPU's details; untouched, they are
    /// while there are few enough to read at a glance (R9).
    pub cpu_cores_expanded: Option<bool>,
    /// Latest isolated per-core CPU utilization snapshot (R9).
    pub latest_cpu_cores: MonitorModuleStatus<Vec<CpuCoreUsage>>,
    /// Latest isolated block-device disk I/O throughput snapshot (R9).
    pub latest_disk_io: MonitorModuleStatus<Vec<DiskIoRate>>,
    /// Selected block device for the disk I/O card/chart (R9).
    pub selected_disk_io_device: Option<String>,
    pub resources_scroll: MonitorScroll,
    pub sampler: ResourceSampler,
    pub latest_resource: Option<ResourceSnapshot>,
    pub selected_disk_mount: Option<String>,
    pub selected_net_iface: Option<String>,

    // --- Processes (R2, R9) ---
    pub processes: Vec<ProcessEntry>,
    pub process_filter: String,
    pub process_filter_preset: ProcessFilterPreset,
    pub process_sort_key: ProcessSortKey,
    pub process_sort_desc: bool,
    pub process_view_mode: ProcessViewMode,
    pub collapsed_tree_pids: HashSet<u32>,
    pub selected_pid: Option<u32>,
    pub process_action_busy: bool,
    /// A PID can disappear and reappear with the same command while the user
    /// reads a confirmation. A later sample must not revive that confirmation.
    process_confirmation_lost_target: bool,
    pub process_notice: Option<(Tone, String)>,
    pub processes_scroll: MonitorScroll,

    // --- Listening Ports & Connections (R9, R10) ---
    pub ports: MonitorModuleStatus<Vec<NetworkPortEntry>>,
    pub port_list: PortList,
    /// The port whose details are shown. Rows can reorder on every probe.
    pub selected_port: Option<PortKey>,

    // --- Containers (R2, R9, R10) ---
    pub container_sub_tab: ContainerSubTab,
    pub engine_pref: ContainerEnginePreference,
    pub privilege: ContainerPrivilege,
    pub container_filter: String,
    pub container_overview: Option<ContainerOverview>,
    pub container_runtime: ContainerRuntimeDetails,
    /// The container, by id, or the image, by [`image_key`], whose details and actions
    /// are shown. Rows can reorder on every probe.
    pub container_actions_for: Option<String>,
    pub container_action_busy: bool,
    pub container_notice: Option<(Tone, String)>,
    /// One per container view, in [`ContainerSubTab::ALL`]'s order.
    pub container_scrolls: [MonitorScroll; 4],

    // --- System Services (R9, R10, R8) ---
    pub services: MonitorModuleStatus<SystemServiceOverview>,
    pub services_filter: String,
    pub service_state_filter: ServiceFilterState,
    /// The service whose details and actions are shown.
    pub selected_service: Option<String>,
    pub service_privilege: ServicePrivilege,
    pub service_action_busy: bool,
    pub service_notice: Option<(Tone, String)>,
    pub services_scroll: MonitorScroll,

    // --- Cross-module AI keepalive (R10) ---
    /// Deadline (Unix ms) until which background resource sampling continues while the
    /// user switched from Monitor to AI on a narrow single-slot dock.
    pub background_keepalive_until_ms: Option<u64>,

    // --- Destructive confirmation (R2) ---
    pub pending_confirm: Option<MonitorConfirm>,
}

impl SessionMonitorState {
    /// Creates a fresh monitor state starting on `initial_tab`.
    #[must_use]
    pub fn new(initial_tab: MonitorTab) -> Self {
        Self {
            active_tab: initial_tab,
            process_sort_key: ProcessSortKey::Cpu,
            process_sort_desc: true,
            ..Self::default()
        }
    }

    /// Whether a resource section shows its details on this surface (R7).
    #[must_use]
    pub fn section_open(&self, section: MonitorChartKind, fullscreen: bool) -> bool {
        self.section_open[section as usize].unwrap_or(fullscreen)
    }

    /// Folds or unfolds a resource section. What the user chose holds on both surfaces;
    /// folding one beside the terminal is no more than its summary there, so the full
    /// screen still opens whole.
    pub fn toggle_section(&mut self, section: MonitorChartKind, fullscreen: bool) {
        let open = !self.section_open(section, fullscreen);
        self.section_open[section as usize] = (open || fullscreen).then_some(open);
        self.chart_hover = None;
        self.open_dropdown = None;
    }

    /// Moves the chosen row of the port, container, image or service table by one and
    /// brings it into view. Answers whether there was a row to choose.
    pub fn step_selection(&mut self, down: bool, fullscreen: bool) -> bool {
        let next = |current: Option<usize>, count: usize| {
            let last = count.checked_sub(1)?;
            Some(match current {
                None => 0,
                Some(row) if down => (row + 1).min(last),
                Some(row) => row.saturating_sub(1),
            })
        };
        match self.active_tab {
            MonitorTab::Ports => {
                let Some(row) = next(self.selected_port_row(), self.port_list.len()) else {
                    return false;
                };
                self.selected_port = self.port_at(row).map(port_key);
                self.port_list
                    .scroll(fullscreen)
                    .scroll_to_item(row, gpui::ScrollStrategy::Center);
            }
            MonitorTab::Services => {
                let names: Vec<_> = self
                    .filtered_services()
                    .into_iter()
                    .take(MAX_PROCESS_ROWS)
                    .map(|service| service.name.clone())
                    .collect();
                let current = names
                    .iter()
                    .position(|name| Some(name) == self.selected_service.as_ref());
                let Some(row) = next(current, names.len()) else {
                    return false;
                };
                self.selected_service = names.into_iter().nth(row);
                self.services_scroll.handle(fullscreen).scroll_to_item(row);
            }
            MonitorTab::Containers => {
                let ids: Vec<String> = match self.container_sub_tab {
                    ContainerSubTab::Containers => self
                        .filtered_containers()
                        .into_iter()
                        .map(|item| item.id.clone())
                        .collect(),
                    ContainerSubTab::Images => {
                        self.filtered_images().into_iter().map(image_key).collect()
                    }
                    ContainerSubTab::Networks | ContainerSubTab::Volumes => return false,
                };
                let current = ids
                    .iter()
                    .position(|id| Some(id) == self.container_actions_for.as_ref());
                let Some(row) = next(current, ids.len()) else {
                    return false;
                };
                self.container_actions_for = ids.into_iter().nth(row);
                self.container_scrolls[self.container_sub_tab as usize]
                    .handle(fullscreen)
                    .scroll_to_item(row);
            }
            MonitorTab::Resources | MonitorTab::Processes => return false,
        }
        true
    }

    /// Cancels any in-flight probe and advances the generation token so late results are ignored.
    pub fn cancel_in_flight(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.fire();
        }
        self.in_flight = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Begins a new probe and returns `(generation, cancel_token)`.
    pub fn begin_probe(&mut self) -> (u64, Cancel) {
        self.cancel_in_flight();
        let cancel = Cancel::new();
        self.cancel = Some(cancel.clone());
        self.in_flight = true;
        (self.generation, cancel)
    }

    /// Switches sub-tab, cancelling in-flight probes and resetting failure state for the new tab.
    pub fn select_tab(&mut self, tab: MonitorTab) {
        if self.active_tab == tab {
            return;
        }
        self.cancel_in_flight();
        self.active_tab = tab;
        self.consecutive_failures = 0;
        self.polling_stopped = false;
        self.last_error = None;
        self.pending_confirm = None;
        self.chart_hover = None;
        self.open_dropdown = None;
        self.container_actions_for = None;
    }

    /// Ensures `active_tab` is enabled in `prefs`; falls back to the first enabled tab.
    pub fn reconcile_tab(&mut self, prefs: &MonitorPrefs) -> bool {
        if prefs.is_tab_enabled(self.active_tab) {
            return true;
        }
        if let Some(next) = prefs.first_enabled_tab() {
            self.select_tab(next);
            true
        } else {
            self.cancel_in_flight();
            false
        }
    }

    /// Resets failure/stopped state so polling resumes immediately on manual retry.
    pub fn retry(&mut self) {
        self.cancel_in_flight();
        self.consecutive_failures = 0;
        self.polling_stopped = false;
        self.last_error = None;
    }

    /// The session is being started again in its own tab: what was shown stays, the
    /// trend breaks where the connection did, and sampling may start afresh.
    pub fn begin_restart(&mut self, now_ms: u64) {
        self.retry();
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.prior_connection = self.samples.map(|sample| sample.is_some());
        self.process_action_busy = false;
        self.container_action_busy = false;
        self.service_action_busy = false;
        self.process_notice = None;
        self.container_notice = None;
        self.service_notice = None;
        self.pending_confirm = None;
        self.open_dropdown = None;
        self.container_actions_for = None;
        self.chart_hover = None;
        if !self.sampler.history().is_empty() {
            self.sampler.record_gap(now_ms);
        }
    }

    /// Whether the CPU figure is missing only because its baseline was just taken: the
    /// first sample, or the first one after a gap. Any other missing figure is one the
    /// host did not report (R7).
    #[must_use]
    pub fn cpu_is_warming(&self) -> bool {
        let mut newest = self.sampler.history().iter().rev();
        newest.next();
        newest.next().is_none_or(|before| {
            before.cpu_percent.is_none()
                && before.memory_percent.is_none()
                && before.disk_percents.is_empty()
                && before.net_rates.is_empty()
        })
    }

    fn scrolls_mut(&mut self) -> impl Iterator<Item = &mut MonitorScroll> {
        [
            &mut self.resources_scroll,
            &mut self.processes_scroll,
            &mut self.services_scroll,
        ]
        .into_iter()
        .chain(self.container_scrolls.iter_mut())
    }

    /// Toggles pause; pausing immediately cancels any in-flight probe and stops AI keepalive.
    pub fn toggle_paused(&mut self) {
        self.paused = !self.paused;
        if self.paused {
            self.background_keepalive_until_ms = None;
            self.cancel_in_flight();
        }
    }

    /// Whether periodic auto-polling may run right now (assuming panel is visible and connected).
    #[must_use]
    pub fn should_poll(&self) -> bool {
        !self.paused && !self.polling_stopped
    }

    /// Applies a successful resource probe sample and updates selected disk/interface defaults.
    #[cfg(test)]
    pub fn apply_resource_sample(&mut self, sample: RawResourceSample) {
        let snapshot = self.sampler.record_sample(sample);
        self.adopt_resource_snapshot(snapshot);
    }

    /// Applies a successful extended resource probe sample with isolated per-core CPU
    /// and block-device disk I/O counters (R9).
    pub fn apply_extended_resource_sample(&mut self, sample: ExtendedResourceSample) {
        let snapshot = self.sampler.record_extended_sample(sample);
        self.adopt_extended_resource_snapshot(snapshot);
    }

    /// Applies a resource snapshot whose rates the local collector already computed (R2),
    /// sharing the same trend history and `None`-gap semantics as SSH samples.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn apply_resource_snapshot(&mut self, snapshot: ResourceSnapshot) {
        self.sampler.record_snapshot(&snapshot);
        self.adopt_resource_snapshot(snapshot);
    }

    /// Applies a pre-computed extended resource snapshot (e.g. from [`LocalMonitor`]) (R9).
    pub fn apply_extended_resource_snapshot(&mut self, snapshot: ExtendedResourceSnapshot) {
        self.sampler.record_extended_snapshot(&snapshot);
        self.adopt_extended_resource_snapshot(snapshot);
    }

    fn adopt_extended_resource_snapshot(&mut self, snapshot: ExtendedResourceSnapshot) {
        self.latest_cpu_cores = snapshot.cpu_cores;
        if let Some(rates) = snapshot.disk_io.data()
            && self
                .selected_disk_io_device
                .as_deref()
                .is_none_or(|dev| !rates.iter().any(|r| r.device == dev))
        {
            self.selected_disk_io_device = rates
                .iter()
                .find(|r| r.active)
                .or_else(|| rates.first())
                .map(|r| r.device.clone());
        }
        self.latest_disk_io = snapshot.disk_io;
        self.adopt_resource_snapshot(snapshot.base);
    }

    /// Capture time of this module's last successful sample, independent of the current tab.
    #[must_use]
    pub fn sampled_at_ms(&self, tab: MonitorTab) -> Option<u64> {
        self.samples[tab as usize]
    }

    /// Retained samples can be viewed after a restart. They cannot be acted on
    /// until their module reports against the new connection, even at identical timestamps.
    #[must_use]
    pub fn sample_predates_connection(&self, tab: MonitorTab) -> bool {
        self.prior_connection[tab as usize] && self.sampled_at_ms(tab).is_some()
    }

    fn mark_success(&mut self, tab: MonitorTab, captured_at_ms: Option<u64>) {
        self.prior_connection[tab as usize] = false;
        self.in_flight = false;
        self.cancel = None;
        self.consecutive_failures = 0;
        self.polling_stopped = false;
        self.last_error = None;
        self.last_updated_ms =
            Some(captured_at_ms.unwrap_or_else(shellune_core::monitor::now_unix_ms));
        self.samples[tab as usize] = self.last_updated_ms;
    }

    fn adopt_resource_snapshot(&mut self, snapshot: ResourceSnapshot) {
        self.mark_success(MonitorTab::Resources, Some(snapshot.captured_at_ms));
        if self
            .selected_disk_mount
            .as_deref()
            .is_none_or(|mount| !snapshot.disks.iter().any(|d| d.mount_point == mount))
        {
            self.selected_disk_mount = ranked_disks(&snapshot.disks)
                .first()
                .map(|d| d.mount_point.clone());
        }
        if self
            .selected_net_iface
            .as_deref()
            .is_none_or(|iface| !snapshot.net.iter().any(|n| n.name == iface))
        {
            self.selected_net_iface = ranked_net_interfaces(&snapshot.net)
                .first()
                .map(|n| n.name.clone());
        }
        self.latest_resource = Some(snapshot);
    }

    /// Applies a successful process probe result.
    pub fn apply_processes(&mut self, processes: Vec<ProcessEntry>) {
        self.mark_success(MonitorTab::Processes, None);
        if let Some(MonitorConfirm::Process { pid, .. }) = &self.pending_confirm {
            let previous = self.processes.iter().find(|p| p.pid == *pid);
            let current = processes.iter().find(|p| p.pid == *pid);
            self.process_confirmation_lost_target |=
                previous.zip(current).is_none_or(|(old, new)| {
                    old.user != new.user
                        || old.command != new.command
                        || old.command_line != new.command_line
                });
        }
        if let Some(pid) = self.selected_pid {
            let previous = self.processes.iter().find(|p| p.pid == pid);
            let current = processes.iter().find(|p| p.pid == pid);
            let replaced = previous
                .zip(current)
                .is_some_and(|(old, new)| old.command != new.command || old.user != new.user);
            if current.is_none() || replaced {
                self.selected_pid = None;
                if self.open_dropdown == Some(MonitorDropdown::ProcessActions) {
                    self.open_dropdown = None;
                }
            }
        }
        self.processes = processes;
    }

    /// Start a new confirmation for the exact process the user just selected.
    pub fn confirm_process(
        &mut self,
        process: &ProcessEntry,
        action: ProcessAction,
        sensitive: bool,
    ) {
        self.process_confirmation_lost_target = false;
        self.pending_confirm = Some(MonitorConfirm::Process {
            pid: process.pid,
            name: process.command.clone(),
            command: process.command_line.clone(),
            action,
            sensitive,
        });
    }

    fn current_process(&self, pid: u32, name: &str, command: &str) -> Option<&ProcessEntry> {
        if self.process_action_busy || self.sample_predates_connection(MonitorTab::Processes) {
            return None;
        }
        self.processes.iter().find(|entry| {
            entry.pid == pid && entry.command == name && entry.command_line == command
        })
    }

    /// Check the row again if a probe completed between drawing it and clicking an action.
    #[must_use]
    pub fn process_target_current(&self, process: &ProcessEntry) -> bool {
        self.current_process(process.pid, &process.command, &process.command_line)
            .is_some_and(|current| current.user == process.user)
    }

    /// Compare the identity the user saw with the latest collected data. Sampling
    /// continues while a confirmation is open, and a PID can be reused.
    #[must_use]
    pub fn confirm_target_current(&self, confirm: &MonitorConfirm) -> bool {
        match confirm {
            MonitorConfirm::Process {
                pid, name, command, ..
            } => {
                !self.process_confirmation_lost_target
                    && self.current_process(*pid, name, command).is_some()
            }
            MonitorConfirm::ContainerAction {
                engine,
                privilege,
                id,
                name,
                ..
            } => {
                !self.container_action_busy
                    && !self.sample_predates_connection(MonitorTab::Containers)
                    && self.container_overview.as_ref().is_some_and(|overview| {
                        overview.engine == *engine
                            && overview.privilege == *privilege
                            && overview.containers.iter().any(|item| {
                                let label = if item.name.is_empty() {
                                    &item.id
                                } else {
                                    &item.name
                                };
                                item.id == *id && label == name
                            })
                    })
            }
            MonitorConfirm::ImageRemove {
                engine,
                privilege,
                id,
                reference,
            } => {
                !self.container_action_busy
                    && !self.sample_predates_connection(MonitorTab::Containers)
                    && self.container_overview.as_ref().is_some_and(|overview| {
                        overview.engine == *engine
                            && overview.privilege == *privilege
                            && overview.images.iter().any(|item| {
                                item.id == *id
                                    && format!("{}:{}", item.repository, item.tag) == *reference
                            })
                    })
            }
            MonitorConfirm::ServiceAction {
                manager,
                privilege,
                name,
                ..
            } => {
                !self.service_action_busy
                    && !self.sample_predates_connection(MonitorTab::Services)
                    && self.service_privilege == *privilege
                    && self.services.data().is_some_and(|overview| {
                        overview.manager == *manager
                            && overview
                                .services
                                .iter()
                                .any(|service| service.name == *name)
                    })
            }
        }
    }

    /// Changing engine or privilege invalidates even a paused list. A late result
    /// from the old probe must not restore controls for the previous engine.
    pub fn set_container_target(
        &mut self,
        engine: ContainerEnginePreference,
        privilege: ContainerPrivilege,
    ) -> bool {
        if self.container_action_busy || (self.engine_pref == engine && self.privilege == privilege)
        {
            return false;
        }
        self.retry();
        self.engine_pref = engine;
        self.privilege = privilege;
        self.container_overview = None;
        self.container_runtime = ContainerRuntimeDetails::default();
        self.samples[MonitorTab::Containers as usize] = None;
        self.container_actions_for = None;
        self.container_notice = None;
        self.pending_confirm = None;
        true
    }

    /// Applies a successful container overview probe result.
    #[cfg(test)]
    pub fn apply_containers(&mut self, overview: ContainerOverview) {
        self.apply_containers_with_runtime((overview, ContainerRuntimeDetails::default()));
    }

    /// Applies a successful container overview paired with isolated live stats and mounts (R9).
    pub fn apply_containers_with_runtime(
        &mut self,
        (overview, runtime): (ContainerOverview, ContainerRuntimeDetails),
    ) {
        self.mark_success(MonitorTab::Containers, None);
        let changed = self.container_overview.as_ref().is_some_and(|previous| {
            previous.engine != overview.engine || previous.privilege != overview.privilege
        });
        if changed
            || self.container_actions_for.as_deref().is_some_and(|id| {
                !overview.containers.iter().any(|item| item.id == id)
                    && !overview.images.iter().any(|item| image_key(item) == id)
            })
        {
            self.container_actions_for = None;
        }
        if changed {
            self.pending_confirm = None;
            self.container_notice = None;
        }
        self.container_overview = Some(overview);
        self.container_runtime = runtime;
    }

    /// Applies an isolated listening-ports probe result (R9).
    ///
    /// `Unavailable` stops auto-polling immediately without polluting `last_error`;
    /// `Error` counts toward [`MAX_CONSECUTIVE_FAILURES`] before stopping auto-retries.
    pub fn apply_ports(&mut self, status: MonitorModuleStatus<Vec<NetworkPortEntry>>) {
        let outcome = module_status_poll_outcome(&status);
        self.ports = status;
        self.index_ports();
        self.apply_module_status_outcome(MonitorTab::Ports, outcome);
    }

    /// Applies an isolated system-services probe result (R9).
    ///
    /// `Unavailable` stops auto-polling immediately without polluting `last_error`;
    /// `Error` counts toward [`MAX_CONSECUTIVE_FAILURES`] before stopping auto-retries.
    pub fn apply_services(&mut self, status: MonitorModuleStatus<SystemServiceOverview>) {
        let outcome = module_status_poll_outcome(&status);
        self.services = status;
        self.apply_module_status_outcome(MonitorTab::Services, outcome);
    }

    fn apply_module_status_outcome(&mut self, tab: MonitorTab, outcome: ModulePollOutcome) {
        self.in_flight = false;
        self.cancel = None;
        match outcome {
            ModulePollOutcome::Available => {
                self.mark_success(tab, None);
            }
            ModulePollOutcome::Unavailable => {
                self.consecutive_failures = MAX_CONSECUTIVE_FAILURES;
                self.polling_stopped = true;
                self.last_error = None;
                self.samples[tab as usize] = None;
            }
            ModulePollOutcome::Error => {
                self.last_error = None;
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                    self.polling_stopped = true;
                }
            }
            ModulePollOutcome::NotProbed => {}
        }
    }

    /// Records a probe failure for the currently active tab.
    #[cfg(test)]
    pub fn apply_failure(&mut self, failure: MonitorFailure, now_ms: u64) {
        self.apply_failure_for_tab(self.active_tab, failure, now_ms);
    }

    /// Records a probe failure for `probed_tab`, appending a trend gap whenever
    /// `probed_tab == MonitorTab::Resources` (including background telemetry/keepalive
    /// probes while another sub-tab is selected) and stopping auto-polling immediately
    /// for deterministic failures or after [`MAX_CONSECUTIVE_FAILURES`].
    pub fn apply_failure_for_tab(
        &mut self,
        probed_tab: MonitorTab,
        failure: MonitorFailure,
        now_ms: u64,
    ) {
        self.in_flight = false;
        self.cancel = None;
        if probed_tab == MonitorTab::Resources {
            self.sampler.record_gap(now_ms);
        }
        if failure.stops_polling_immediately() {
            self.consecutive_failures = MAX_CONSECUTIVE_FAILURES;
            self.polling_stopped = true;
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                self.polling_stopped = true;
            }
        }
        self.last_error = Some(failure);
    }

    /// Cycles or sets the process sort column (clicking active column flips direction).
    pub fn toggle_process_sort(&mut self, key: ProcessSortKey) {
        if self.process_sort_key == key {
            self.process_sort_desc = !self.process_sort_desc;
        } else {
            self.process_sort_key = key;
            self.process_sort_desc = matches!(
                key,
                ProcessSortKey::Cpu | ProcessSortKey::Mem | ProcessSortKey::Rss
            );
        }
    }

    /// Count direct matches separately from ancestors made visible in tree mode.
    #[must_use]
    pub fn process_list(&self) -> ProcessList<'_> {
        let mut rows: Vec<_> = match self.process_view_mode {
            ProcessViewMode::Table => self
                .filtered_processes()
                .into_iter()
                .map(|p| (None, p))
                .collect(),
            ProcessViewMode::Tree => self
                .filtered_process_tree()
                .into_iter()
                .map(|(tree, proc)| (Some(tree), proc))
                .collect(),
        };
        let before_cap = rows.len();
        let matched = if !self.process_filter_active() {
            self.processes.len()
        } else {
            rows.iter()
                .filter(|(t, _)| t.as_ref().is_none_or(|row| row.is_direct_match))
                .count()
        };
        if before_cap > MAX_PROCESS_ROWS {
            if let Some(pid) = self.selected_pid
                && let Some(offset) = rows[MAX_PROCESS_ROWS..]
                    .iter()
                    .position(|(_, proc)| proc.pid == pid)
            {
                rows.swap(MAX_PROCESS_ROWS, MAX_PROCESS_ROWS + offset);
                rows.truncate(MAX_PROCESS_ROWS + 1);
            } else {
                rows.truncate(MAX_PROCESS_ROWS);
            }
        }
        ProcessList {
            rows,
            matched,
            before_cap,
        }
    }

    pub fn process_filter_active(&self) -> bool {
        !self.process_filter.trim().is_empty()
            || self.process_filter_preset != ProcessFilterPreset::All
    }

    /// Counts running and zombie processes in the full snapshot.
    #[must_use]
    pub fn process_state_counts(&self) -> (usize, usize) {
        let mut running = 0usize;
        let mut zombie = 0usize;
        for proc in &self.processes {
            if is_running_state(&proc.state) {
                running += 1;
            } else if is_zombie_state(&proc.state) {
                zombie += 1;
            }
        }
        (running, zombie)
    }

    /// A summary outside the monitor must use the same freshness window
    /// and connection generation as diagnostics.
    #[must_use]
    pub fn has_recent_sample(&self, tab: MonitorTab, now_ms: u64, prefs: &MonitorPrefs) -> bool {
        let max_age = DIAGNOSTIC_WINDOW_MS.max(u64::from(prefs.interval_secs()) * 2_000);
        self.sampled_at_ms(tab).is_some_and(|at| {
            !self.sample_predates_connection(tab) && now_ms.abs_diff(at) <= max_age
        })
    }

    /// The user's chosen interface also drives the terminal's live rates.
    #[must_use]
    pub fn active_interface<'a>(
        &self,
        interfaces: &'a [NetInterfaceRate],
    ) -> Option<&'a NetInterfaceRate> {
        self.selected_net_iface
            .as_deref()
            .and_then(|name| interfaces.iter().find(|iface| iface.name == name))
            .or_else(|| ranked_net_interfaces(interfaces).first().copied())
    }

    /// Only combine recent samples from one connection. Checking this while drawing
    /// the diagnostic action does not sort or copy the process table.
    #[must_use]
    pub fn can_rank_processes(&self, now_ms: u64, prefs: &MonitorPrefs) -> bool {
        prefs.processes_enabled()
            && [MonitorTab::Resources, MonitorTab::Processes]
                .into_iter()
                .all(|tab| self.has_recent_sample(tab, now_ms, prefs))
            && self.processes.iter().any(|p| valid_cpu(p).is_some())
    }

    /// Host diagnoses describe the whole host, independent of list queries, sorting,
    /// selection or tree expansion.
    #[must_use]
    pub fn diagnostic_processes(&self, now_ms: u64, prefs: &MonitorPrefs) -> Vec<&ProcessEntry> {
        if !self.can_rank_processes(now_ms, prefs) {
            return Vec::new();
        }
        let mut ranked: Vec<_> = self
            .processes
            .iter()
            .filter_map(|process| {
                let cpu = valid_cpu(process)?;
                Some((cpu, process))
            })
            .collect();
        ranked.sort_unstable_by(|(a, first), (b, second)| {
            b.total_cmp(a).then_with(|| first.pid.cmp(&second.pid))
        });
        ranked
            .into_iter()
            .take(DIAGNOSTIC_PROCESS_LIMIT)
            .map(|(_, proc)| proc)
            .collect()
    }

    fn process_matches(&self, entry: &ProcessEntry, query: &str) -> bool {
        let preset_ok = match self.process_filter_preset {
            ProcessFilterPreset::All => true,
            ProcessFilterPreset::Running => is_running_state(&entry.state),
            ProcessFilterPreset::HighCpu => valid_cpu(entry).is_some_and(|pct| pct >= 5.0),
        };
        preset_ok
            && (query.is_empty()
                || entry.pid.to_string().contains(query)
                || entry.user.to_ascii_lowercase().contains(query)
                || entry.state.to_ascii_lowercase().contains(query)
                || entry.command.to_ascii_lowercase().contains(query)
                || entry.command_line.to_ascii_lowercase().contains(query))
    }

    fn compare_processes(&self, a: &ProcessEntry, b: &ProcessEntry) -> std::cmp::Ordering {
        let desc = self.process_sort_desc;
        // Unreadable values (`None`) always sort last, whichever the direction (R2, R3).
        let by_optional_f32 = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(a), Some(b)) => {
                let ord = a.total_cmp(&b);
                if desc { ord.reverse() } else { ord }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        let by_optional_u64 = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => {
                let ord = a.cmp(&b);
                if desc { ord.reverse() } else { ord }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };

        let ord = match self.process_sort_key {
            ProcessSortKey::Cpu => {
                return by_optional_f32(valid_cpu(a), valid_cpu(b)).then_with(|| a.pid.cmp(&b.pid));
            }
            ProcessSortKey::Mem => {
                return by_optional_f32(a.mem_percent, b.mem_percent)
                    .then_with(|| a.pid.cmp(&b.pid));
            }
            ProcessSortKey::Rss => {
                return by_optional_u64(a.rss_kib, b.rss_kib).then_with(|| a.pid.cmp(&b.pid));
            }
            ProcessSortKey::User => a
                .user
                .to_ascii_lowercase()
                .cmp(&b.user.to_ascii_lowercase()),
            ProcessSortKey::Pid => a.pid.cmp(&b.pid),
            ProcessSortKey::Name => a
                .command
                .to_ascii_lowercase()
                .cmp(&b.command.to_ascii_lowercase()),
        };
        let ordered = if desc { ord.reverse() } else { ord };
        ordered.then_with(|| a.pid.cmp(&b.pid))
    }

    /// Processes filtered by the active query and preset and ordered by the selected column.
    #[must_use]
    pub fn filtered_processes(&self) -> Vec<&ProcessEntry> {
        let query = self.process_filter.trim().to_ascii_lowercase();
        let mut rows: Vec<_> = self
            .processes
            .iter()
            .filter(|p| self.process_matches(p, &query))
            .collect();
        rows.sort_by(|a, b| self.compare_processes(a, b));
        rows
    }

    /// Flattened process tree rows ordered by the active sort column, retaining ancestor
    /// nodes when a filter/preset is active and skipping children of collapsed PIDs (R9).
    #[must_use]
    pub fn filtered_process_tree(&self) -> Vec<(ProcessTreeRow, &ProcessEntry)> {
        let mut sorted = self.processes.clone();
        sorted.sort_by(|a, b| self.compare_processes(a, b));
        let filter_active = self.process_filter_active();
        let matched_set: Option<HashSet<u32>> = filter_active.then(|| {
            let query = self.process_filter.trim().to_ascii_lowercase();
            sorted
                .iter()
                .filter(|p| self.process_matches(p, &query))
                .map(|p| p.pid)
                .collect()
        });

        let tree_rows = build_process_tree(&sorted, matched_set.as_ref());
        let by_pid: HashMap<u32, &ProcessEntry> = self
            .processes
            .iter()
            .map(|entry| (entry.pid, entry))
            .collect();

        // Hide descendants of collapsed nodes when no search filter is forcing expansion.
        let mut hidden_depth: Option<usize> = None;
        let mut out = Vec::with_capacity(tree_rows.len());
        for row in tree_rows {
            if let Some(depth) = hidden_depth {
                if row.depth > depth {
                    continue;
                }
                hidden_depth = None;
            }
            if !filter_active && row.has_children && self.collapsed_tree_pids.contains(&row.pid) {
                hidden_depth = Some(row.depth);
            }
            if let Some(&entry) = by_pid.get(&row.pid) {
                out.push((row, entry));
            }
        }
        out
    }

    /// Toggles collapsed/expanded state for a parent node in the process tree (R9).
    pub fn toggle_tree_node(&mut self, pid: u32) {
        if !self.collapsed_tree_pids.remove(&pid) {
            self.collapsed_tree_pids.insert(pid);
        }
    }

    /// Counts `(total, active, failed)` system services in the current snapshot (R9).
    #[must_use]
    pub fn service_state_counts(&self) -> (usize, usize, usize) {
        let Some(overview) = self.services.data() else {
            return (0, 0, 0);
        };
        let total = overview.services.len();
        let active = overview
            .services
            .iter()
            .filter(|s| matches!(s.state, ServiceState::Active | ServiceState::Activating))
            .count();
        let failed = overview
            .services
            .iter()
            .filter(|s| matches!(s.state, ServiceState::Failed))
            .count();
        (total, active, failed)
    }

    /// System services matching `service_state_filter` and `services_filter` (R9).
    #[must_use]
    pub fn filtered_services(&self) -> Vec<&SystemServiceEntry> {
        let Some(overview) = self.services.data() else {
            return Vec::new();
        };
        let query = self.services_filter.trim().to_ascii_lowercase();
        let state_filter = self.service_state_filter;
        overview
            .services
            .iter()
            .filter(|svc| {
                if !state_filter.matches(svc.state) {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                svc.name.to_ascii_lowercase().contains(&query)
                    || svc.description.to_ascii_lowercase().contains(&query)
                    || svc.sub_state.to_ascii_lowercase().contains(&query)
                    || svc.state.label().contains(&query)
            })
            .collect()
    }

    /// Containers matching `container_filter`.
    #[must_use]
    pub fn filtered_containers(&self) -> Vec<&ContainerInfo> {
        let Some(overview) = self.container_overview.as_ref() else {
            return Vec::new();
        };
        let query = self.container_filter.trim().to_ascii_lowercase();
        overview
            .containers
            .iter()
            .filter(|c| {
                query.is_empty()
                    || c.name.to_ascii_lowercase().contains(&query)
                    || c.id.to_ascii_lowercase().contains(&query)
                    || c.image.to_ascii_lowercase().contains(&query)
                    || c.state.to_ascii_lowercase().contains(&query)
                    || c.status.to_ascii_lowercase().contains(&query)
                    || c.ports.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    /// Images matching `container_filter`.
    #[must_use]
    pub fn filtered_images(&self) -> Vec<&ContainerImage> {
        let Some(overview) = self.container_overview.as_ref() else {
            return Vec::new();
        };
        let query = self.container_filter.trim().to_ascii_lowercase();
        overview
            .images
            .iter()
            .filter(|img| {
                query.is_empty()
                    || img.repository.to_ascii_lowercase().contains(&query)
                    || img.tag.to_ascii_lowercase().contains(&query)
                    || img.id.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    /// Networks matching `container_filter`.
    #[must_use]
    pub fn filtered_networks(&self) -> Vec<&ContainerNetwork> {
        let Some(overview) = self.container_overview.as_ref() else {
            return Vec::new();
        };
        let query = self.container_filter.trim().to_ascii_lowercase();
        overview
            .networks
            .iter()
            .filter(|net| {
                query.is_empty()
                    || net.name.to_ascii_lowercase().contains(&query)
                    || net.driver.to_ascii_lowercase().contains(&query)
                    || net.id.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    /// Volumes matching `container_filter`.
    #[must_use]
    pub fn filtered_volumes(&self) -> Vec<&ContainerVolume> {
        let Some(overview) = self.container_overview.as_ref() else {
            return Vec::new();
        };
        let query = self.container_filter.trim().to_ascii_lowercase();
        overview
            .volumes
            .iter()
            .filter(|vol| {
                query.is_empty()
                    || vol.name.to_ascii_lowercase().contains(&query)
                    || vol.driver.to_ascii_lowercase().contains(&query)
                    || vol.mountpoint.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    /// Timestamped CPU series for the active [`Self::time_window`] (R8).
    #[must_use]
    pub fn cpu_series(&self) -> TrendSeriesF32 {
        self.sampler.cpu_series(self.time_window)
    }

    /// Timestamped memory series for the active [`Self::time_window`] (R8).
    #[must_use]
    pub fn memory_series(&self) -> TrendSeriesF32 {
        self.sampler.memory_series(self.time_window)
    }

    /// Timestamped disk capacity usage series for `selected_disk_mount` over [`Self::time_window`] (R8).
    #[must_use]
    pub fn selected_disk_series(&self) -> TrendSeriesF32 {
        let Some(mount) = self.selected_disk_mount.as_deref() else {
            return Vec::new();
        };
        self.sampler.disk_usage_series(mount, self.time_window)
    }

    /// Timestamped block-device disk I/O `(read_B/s, write_B/s)` series for `selected_disk_io_device` (R8, R9).
    #[must_use]
    pub fn selected_disk_io_series(&self) -> (TrendSeriesF64, TrendSeriesF64) {
        let Some(device) = self.selected_disk_io_device.as_deref() else {
            return (Vec::new(), Vec::new());
        };
        self.sampler.disk_io_series(device, self.time_window)
    }

    /// Timestamped network `(rx_B/s, tx_B/s)` series for `selected_net_iface` over [`Self::time_window`] (R8).
    #[must_use]
    pub fn selected_net_series(&self) -> (TrendSeriesF64, TrendSeriesF64) {
        let Some(iface) = self.selected_net_iface.as_deref() else {
            return (Vec::new(), Vec::new());
        };
        self.sampler.net_series(iface, self.time_window)
    }
}

/// What tells one image row from another: an image with several tags is several rows
/// that share its id.
#[must_use]
pub fn image_key(image: &ContainerImage) -> String {
    format!("{} {}:{}", image.id, image.repository, image.tag)
}

/// Window-wide container for per-session remote monitor state.
#[derive(Debug, Default)]
pub struct MonitorCenter {
    sessions: HashMap<SessionId, SessionMonitorState>,
    /// Monotonic token driving the single active window-level polling timer.
    pub poll_timer_generation: u64,
    /// Session whose periodic poll timer is currently armed, if any.
    pub poll_timer_session: Option<SessionId>,
    /// Prevents queueing duplicate render-time poll sync callbacks in one frame.
    pub poll_reconcile_pending: bool,
    /// Last rendered value of whether the bottom-bar telemetry pill fits in the viewport.
    last_telemetry_pill_fits: Option<bool>,
    /// Whether the window is in the background; no probe runs until it comes back (R2).
    pub window_inactive: bool,
    /// The session the full-screen page was opened for, while that page is open (R8).
    pub fullscreen_session: Option<SessionId>,
    /// Holds the shown data still: no probe is dispatched (capture fixtures only).
    pub frozen: bool,
    /// The session and the control of the monitor that had the keyboard in the last
    /// frame, for when that control is gone from the next one.
    pub keyboard: Option<(SessionId, gpui::FocusHandle)>,
    /// The collector of this machine, created the first time a local tab is monitored
    /// and shared by every local session of the window (R2).
    local: Option<Arc<LocalMonitor>>,
    /// Number of probe dispatches started by the view (verified by tests to assert zero probing).
    #[cfg(test)]
    pub probe_dispatch_count: usize,
    /// Number of process actions (signals, End process) dispatched, for tests.
    #[cfg(test)]
    pub process_action_count: usize,
    /// Service lifecycle actions dispatched, for tests.
    #[cfg(test)]
    pub service_action_log: Vec<(ServiceManagerKind, String, ServiceAction, ServicePrivilege)>,
    /// Optional scripted result for service lifecycle actions in tests.
    #[cfg(test)]
    pub service_action_mock_result: Option<Result<(), MonitorError>>,
    /// Local terminals a container's logs or shell would have opened, for tests.
    #[cfg(test)]
    pub local_launches: Vec<shellune_core::LocalShell>,
}

impl MonitorCenter {
    /// The shared local-machine collector, created on first use (R2).
    pub fn local_monitor(&mut self) -> Arc<LocalMonitor> {
        self.local
            .get_or_insert_with(|| Arc::new(LocalMonitor::new()))
            .clone()
    }

    /// Records whether the bottom-bar telemetry pill currently fits in the viewport,
    /// returning `true` only when the value changed relative to the previous frame.
    pub fn note_telemetry_pill_fits(&mut self, fits: bool) -> bool {
        let changed = self.last_telemetry_pill_fits != Some(fits);
        self.last_telemetry_pill_fits = Some(fits);
        changed
    }

    /// Returns the state for `session`, if already initialized.
    #[must_use]
    pub fn get(&self, session: SessionId) -> Option<&SessionMonitorState> {
        self.sessions.get(&session)
    }

    /// Returns mutable state for `session`, if already initialized.
    pub fn get_mut(&mut self, session: SessionId) -> Option<&mut SessionMonitorState> {
        self.sessions.get_mut(&session)
    }

    /// Only update the session that issued this action. The same tab can now
    /// hold a new SSH connection with a different command in progress.
    pub fn action_state(
        &mut self,
        session: SessionId,
        connection: u64,
    ) -> Option<&mut SessionMonitorState> {
        self.get_mut(session)
            .filter(|state| state.connection_generation == connection)
    }

    /// Gets or creates state for `session`, reconciling the active tab with `prefs`.
    pub fn ensure(&mut self, session: SessionId, prefs: &MonitorPrefs) -> &mut SessionMonitorState {
        let initial = prefs.first_enabled_tab().unwrap_or(MonitorTab::Resources);
        let state = self
            .sessions
            .entry(session)
            .or_insert_with(|| SessionMonitorState::new(initial));
        state.reconcile_tab(prefs);
        state
    }

    /// Records that the full-screen page now shows `session`, at the place its lists
    /// were left beside the terminal.
    pub fn enter_fullscreen(&mut self, session: SessionId) {
        if self.fullscreen_session == Some(session) {
            return;
        }
        self.leave_fullscreen();
        self.fullscreen_session = Some(session);
        if let Some(state) = self.sessions.get_mut(&session) {
            state
                .scrolls_mut()
                .for_each(MonitorScroll::enter_fullscreen);
            state.port_list.enter_fullscreen();
        }
    }

    /// Records that the full-screen page is gone, carrying its scrolling back.
    pub fn leave_fullscreen(&mut self) {
        if let Some(session) = self.fullscreen_session.take()
            && let Some(state) = self.sessions.get_mut(&session)
        {
            state
                .scrolls_mut()
                .for_each(MonitorScroll::leave_fullscreen);
            // A picker of a section that is a summary there would stay open unseen.
            let section = match state.open_dropdown {
                Some(MonitorDropdown::DiskMount | MonitorDropdown::DiskIoDevice) => {
                    Some(MonitorChartKind::Disk)
                }
                Some(MonitorDropdown::NetIface) => Some(MonitorChartKind::Network),
                _ => None,
            };
            if section.is_some_and(|section| !state.section_open(section, false)) {
                state.open_dropdown = None;
            }
            state.port_list.leave_fullscreen();
        }
    }

    /// Cancels every in-flight probe across all sessions and invalidates the poll timer.
    pub fn stop_all_polling(&mut self) {
        self.poll_timer_generation = self.poll_timer_generation.wrapping_add(1);
        self.poll_timer_session = None;
        for state in self.sessions.values_mut() {
            state.cancel_in_flight();
        }
    }

    /// Cancels in-flight probes for all sessions except `keep`.
    pub fn cancel_except(&mut self, keep: Option<SessionId>) {
        for (id, state) in &mut self.sessions {
            if Some(*id) != keep {
                state.cancel_in_flight();
            }
        }
    }

    /// Removes and cancels monitoring state for a closed session.
    pub fn remove(&mut self, session: SessionId) {
        if let Some(mut state) = self.sessions.remove(&session) {
            state.cancel_in_flight();
        }
    }

    /// Reconciles every session's active tab against updated [`MonitorPrefs`].
    pub fn reconcile_all(&mut self, prefs: &MonitorPrefs) {
        if !prefs.any_enabled() {
            self.stop_all_polling();
            return;
        }
        for state in self.sessions.values_mut() {
            state.reconcile_tab(prefs);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModulePollOutcome {
    NotProbed,
    Available,
    Unavailable,
    Error,
}

const fn module_status_poll_outcome<T>(status: &MonitorModuleStatus<T>) -> ModulePollOutcome {
    match status {
        MonitorModuleStatus::NotProbed => ModulePollOutcome::NotProbed,
        MonitorModuleStatus::Available(_) => ModulePollOutcome::Available,
        MonitorModuleStatus::Unavailable { .. } => ModulePollOutcome::Unavailable,
        MonitorModuleStatus::Error { .. } => ModulePollOutcome::Error,
    }
}

fn valid_cpu(process: &ProcessEntry) -> Option<f32> {
    process
        .cpu_percent
        .filter(|pct| pct.is_finite() && *pct >= 0.0)
}

fn is_running_state(state: &str) -> bool {
    let trimmed = state.trim();
    trimmed.starts_with('R') || trimmed.eq_ignore_ascii_case("running")
}

fn is_zombie_state(state: &str) -> bool {
    let trimmed = state.trim();
    trimmed.starts_with('Z') || trimmed.eq_ignore_ascii_case("zombie")
}

/// Whether `name` is a loopback network interface (`lo`, `lo0`, Windows "Loopback …").
#[must_use]
pub fn is_loopback_iface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "lo" || lower.starts_with("lo0") || lower.contains("loopback")
}

/// Whether `name` is a virtual, tunnel, container, or macOS peer-to-peer interface that
/// should rank below primary physical interfaces when picking the default monitor target.
#[must_use]
pub fn is_virtual_iface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("anpi")
        || lower.starts_with("awdl")
        || lower.starts_with("llw")
        || lower.starts_with("ap")
        || lower.starts_with("gif")
        || lower.starts_with("stf")
        || lower.starts_with("utun")
        || lower.starts_with("bridge")
        || lower.starts_with("veth")
        || lower.starts_with("docker")
        || lower.starts_with("br-")
        || lower.starts_with("cali")
        || lower.starts_with("flannel")
        || lower.starts_with("cni")
        || lower.starts_with("virbr")
        || lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("wg")
        || lower.starts_with("tailscale")
        || lower.starts_with("feth")
        || lower.starts_with("pktap")
        || lower.starts_with("ipsec")
        || lower.starts_with("vmenet")
}

fn net_iface_rank(iface: &NetInterfaceRate) -> (u8, bool, u8) {
    let name = iface.name.as_str();
    let lower = name.to_ascii_lowercase();
    let kind = if is_loopback_iface(name) {
        3
    } else if is_virtual_iface(name) {
        2
    } else if lower == "en0"
        || lower == "eth0"
        || lower.starts_with("en")
        || lower.starts_with("eth")
        || lower.starts_with("wl")
        || lower.contains("wi-fi")
        || lower.contains("ethernet")
    {
        0
    } else {
        1
    };
    let has_traffic = iface.rx_bytes_per_sec.unwrap_or(0.0) > 0.0
        || iface.tx_bytes_per_sec.unwrap_or(0.0) > 0.0
        || iface.rx_bytes_total > 0
        || iface.tx_bytes_total > 0;
    let exact_primary = u8::from(!(lower == "en0" || lower == "eth0"));
    (kind, !has_traffic, exact_primary)
}

/// Network interfaces ordered with active physical interfaces first, virtual/container
/// interfaces demoted, and loopback last.
#[must_use]
pub fn ranked_net_interfaces(ifaces: &[NetInterfaceRate]) -> Vec<&NetInterfaceRate> {
    let mut ranked: Vec<&NetInterfaceRate> = ifaces.iter().collect();
    ranked.sort_by(|a, b| {
        net_iface_rank(a)
            .cmp(&net_iface_rank(b))
            .then_with(|| {
                let a_total = a.rx_bytes_total.saturating_add(a.tx_bytes_total);
                let b_total = b.rx_bytes_total.saturating_add(b.tx_bytes_total);
                b_total.cmp(&a_total)
            })
            .then_with(|| a.name.cmp(&b.name))
    });
    ranked
}

/// Mount points that are implementation details of the OS rather than volumes a user
/// thinks about: macOS APFS system volumes, container layers, and pseudo filesystems.
fn is_system_mount(mount: &str, filesystem: &str) -> bool {
    let fs_lower = filesystem.to_ascii_lowercase();
    (mount.starts_with("/System/Volumes/") && mount != "/System/Volumes/Data")
        || mount == "/private/var/vm"
        || mount.starts_with("/dev")
        || mount.starts_with("/run")
        || mount.starts_with("/sys")
        || mount.starts_with("/proc")
        || mount.starts_with("/snap/")
        || mount.starts_with("/Library/Developer/CoreSimulator/")
        || mount.starts_with("/var/lib/docker/")
        || mount.starts_with("/var/lib/containerd/")
        || mount.starts_with("/var/lib/kubelet/")
        || mount == "/boot/efi"
        || mount == "/etc/hosts"
        || mount == "/etc/resolv.conf"
        || mount == "/etc/hostname"
        || matches!(
            fs_lower.as_str(),
            "tmpfs" | "devtmpfs" | "overlay" | "squashfs" | "udev" | "shm" | "nsfs"
        )
}

fn disk_rank(mount: &str) -> u8 {
    if mount == "/" {
        0
    } else if mount == "/System/Volumes/Data" || mount == "/home" {
        1
    } else if mount.starts_with("/Volumes/")
        || mount.starts_with("/mnt/")
        || mount.starts_with("/media/")
        || mount.len() <= 3 && mount.as_bytes().get(1) == Some(&b':')
    {
        2
    } else {
        3
    }
}

/// Disks in the order the mount picker lists them, system volumes left out (R2, R3).
///
/// `/` first, then the macOS data volume or `/home`, then user-visible volumes and
/// drive letters, then the rest; macOS APFS system volumes and pseudo filesystems are
/// hidden unless nothing else is left.
#[must_use]
pub fn ranked_disks(disks: &[DiskMountUsage]) -> Vec<&DiskMountUsage> {
    let mut visible: Vec<&DiskMountUsage> = disks
        .iter()
        .filter(|disk| !is_system_mount(&disk.mount_point, &disk.filesystem))
        .collect();
    if visible.is_empty() {
        visible = disks.iter().collect();
    }
    visible.sort_by(|a, b| {
        disk_rank(&a.mount_point)
            .cmp(&disk_rank(&b.mount_point))
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    visible
}

/// Builds a concise, redacted diagnostic summary of the current monitor snapshot for AI chat.
#[must_use]
pub fn format_host_monitor_summary(
    target_label: &str,
    snapshot: &ResourceSnapshot,
    top_processes: &[&ProcessEntry],
) -> String {
    let mut lines = vec![format!("Target: {target_label}")];
    if let Some(host) = snapshot.host.hostname.as_deref() {
        lines.push(format!("Hostname: {host}"));
    }
    if let Some(os) = snapshot.host.os_name.as_deref() {
        lines.push(format!("OS: {os}"));
    }
    if let Some(load) = snapshot.host.load_avg {
        let cores = snapshot
            .host
            .cpu_cores
            .map(|c| format!(" ({c} cores)"))
            .unwrap_or_default();
        lines.push(format!(
            "Load (1/5/15): {:.2} / {:.2} / {:.2}{cores}",
            load[0], load[1], load[2]
        ));
    }
    if let Some(cpu) = snapshot.cpu_percent {
        let breakdown = snapshot
            .cpu_breakdown
            .map(|b| {
                format!(
                    " (user {:.1}%, sys {:.1}%, iowait {:.1}%)",
                    b.user_percent, b.system_percent, b.iowait_percent
                )
            })
            .unwrap_or_default();
        lines.push(format!("CPU: {cpu:.1}%{breakdown}"));
    }
    if let Some(mem) = snapshot.memory {
        let cache = mem
            .cached_bytes
            .map(|c| format!(", cache {}", format_bytes(c)))
            .unwrap_or_default();
        lines.push(format!(
            "Memory: {:.1}% ({} / {}, avail {}{cache})",
            mem.usage_percent,
            format_bytes(mem.used_bytes),
            format_bytes(mem.total_bytes),
            format_bytes(mem.available_bytes),
        ));
    }
    if let Some(swap) = snapshot.swap {
        lines.push(format!(
            "Swap: {:.1}% ({} / {})",
            swap.usage_percent,
            format_bytes(swap.used_bytes),
            format_bytes(swap.total_bytes),
        ));
    }
    let disks = ranked_disks(&snapshot.disks);
    if !disks.is_empty() {
        lines.push("Disks:".to_owned());
        for disk in disks.iter().take(5) {
            lines.push(format!(
                "  {} {:.1}% ({} / {})",
                disk.mount_point,
                disk.usage_percent,
                format_bytes(disk.used_bytes),
                format_bytes(disk.total_bytes),
            ));
        }
    }
    if let Some(net) = ranked_net_interfaces(&snapshot.net).first() {
        lines.push(format!(
            "Network ({}): RX {} (total {}), TX {} (total {})",
            net.name,
            format_rate(net.rx_bytes_per_sec),
            format_bytes(net.rx_bytes_total),
            format_rate(net.tx_bytes_per_sec),
            format_bytes(net.tx_bytes_total),
        ));
    }
    if !top_processes.is_empty() {
        lines.push("Top processes by CPU:".to_owned());
        for proc in top_processes.iter().take(DIAGNOSTIC_PROCESS_LIMIT) {
            let cpu = format_percent(proc.cpu_percent, "N/A");
            let mem = format_percent(proc.mem_percent, "N/A");
            let rss = proc.rss_kib.map_or_else(
                || "N/A".to_owned(),
                |k| format_bytes(k.saturating_mul(1024)),
            );
            lines.push(format!(
                "  PID {} {} (user {}, CPU {}, MEM {}, RSS {}): {}",
                proc.pid, proc.command, proc.user, cpu, mem, rss, proc.command_line
            ));
        }
    }
    shellune_core::redact::redact_sensitive_text(&lines.join("\n"), &[]).text
}

/// Builds a concise, redacted diagnostic summary of one process for AI chat.
#[must_use]
pub fn format_process_monitor_summary(target_label: &str, proc: &ProcessEntry) -> String {
    let rss = proc.rss_kib.map_or_else(
        || "N/A".to_owned(),
        |k| format_bytes(k.saturating_mul(1024)),
    );
    let text = format!(
        "Target: {target_label}\nPID: {} (PPID: {})\nName: {}\nUser: {}\nState: {}\nCPU: {}\nMemory: {} (RSS: {})\nElapsed: {}\nCommand: {}",
        proc.pid,
        proc.ppid
            .map_or_else(|| "N/A".to_owned(), |p| p.to_string()),
        proc.command,
        if proc.user.trim().is_empty() {
            "N/A"
        } else {
            &proc.user
        },
        if proc.state.trim().is_empty() {
            "N/A"
        } else {
            &proc.state
        },
        format_percent(proc.cpu_percent, "N/A"),
        format_percent(proc.mem_percent, "N/A"),
        rss,
        proc.elapsed.as_deref().unwrap_or("N/A"),
        proc.command_line,
    );
    shellune_core::redact::redact_sensitive_text(&text, &[]).text
}

/// Builds a concise, redacted diagnostic summary of one container for AI chat (R10).
#[must_use]
pub fn format_container_monitor_summary(
    target_label: &str,
    container: &ContainerInfo,
    stats: Option<&ContainerLiveStats>,
    mounts: Option<&[ContainerMountSummary]>,
) -> String {
    let mut lines = vec![
        format!("Target: {target_label}"),
        format!(
            "Container: {} ({})",
            if container.name.is_empty() {
                &container.id
            } else {
                &container.name
            },
            container.id
        ),
        format!("Image: {}", container.image),
        format!("State: {} ({})", container.state, container.status),
    ];
    if !container.ports.trim().is_empty() {
        lines.push(format!("Ports: {}", container.ports));
    }
    if let Some(st) = stats {
        let cpu = format_percent(st.cpu_percent, "N/A");
        let mem = format_percent(st.mem_percent, "N/A");
        lines.push(format!(
            "Live stats: CPU {cpu}, MEM {mem} ({}), Net I/O {}, Block I/O {}",
            st.mem_usage_text, st.net_io_text, st.block_io_text
        ));
    }
    if let Some(mounts) = mounts
        && !mounts.is_empty()
    {
        lines.push("Mounts:".to_owned());
        for mount in mounts.iter().take(6) {
            let mode = match mount.read_only {
                Some(true) => " (ro)",
                Some(false) => " (rw)",
                None => "",
            };
            lines.push(format!(
                "  [{}] {} -> {}{mode}",
                mount.mount_type, mount.source, mount.destination
            ));
        }
    }
    shellune_core::redact::redact_sensitive_text(&lines.join("\n"), &[]).text
}

/// Present IPv6 addresses unambiguously, including link-local scope IDs.
#[must_use]
pub fn format_socket_endpoint(address: &str, port: u16) -> String {
    if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]:{port}")
    } else {
        format!("{address}:{port}")
    }
}

/// Builds a concise, redacted diagnostic summary of one listening port for AI chat (R10).
#[must_use]
pub fn format_port_monitor_summary(target_label: &str, entry: &NetworkPortEntry) -> String {
    let proc_text = match (entry.pid, entry.process_name.as_deref()) {
        (Some(pid), Some(name)) => format!("{name} (PID {pid})"),
        (Some(pid), None) => format!("PID {pid}"),
        (None, Some(name)) => name.to_owned(),
        (None, None) => "N/A".to_owned(),
    };
    let text = format!(
        "Target: {target_label}\nProtocol: {}\nBind: {}\nState: {}\nProcess: {}",
        entry.protocol.label(),
        format_socket_endpoint(&entry.local_address, entry.local_port),
        entry.state,
        proc_text,
    );
    shellune_core::redact::redact_sensitive_text(&text, &[]).text
}

/// Builds a concise, redacted diagnostic summary of one system service for AI chat (R10).
#[must_use]
pub fn format_service_monitor_summary(
    target_label: &str,
    manager: ServiceManagerKind,
    service: &SystemServiceEntry,
) -> String {
    let mut lines = vec![
        format!("Target: {target_label}"),
        format!("Service manager: {}", manager.label()),
        format!("Service: {}", service.name),
        format!("State: {} ({})", service.state.label(), service.sub_state),
    ];
    if let Some(load) = service.load_state.as_deref() {
        lines.push(format!("Load: {load}"));
    }
    if let Some(pid) = service.pid {
        lines.push(format!("PID: {pid}"));
    }
    if !service.description.trim().is_empty() {
        lines.push(format!("Description: {}", service.description));
    }
    shellune_core::redact::redact_sensitive_text(&lines.join("\n"), &[]).text
}

/// Formats a Unix-ms timestamp into compact `HH:MM:SS` for interactive chart tooltips (R8).
#[must_use]
pub fn format_sample_clock(timestamp_ms: u64) -> String {
    let total_secs = timestamp_ms / 1_000;
    let day_secs = total_secs % 86_400;
    let hours = day_secs / 3_600;
    let mins = (day_secs % 3_600) / 60;
    let secs = day_secs % 60;
    format!("{hours:02}:{mins:02}:{secs:02}")
}

/// Formats an optional percentage with one decimal, or `placeholder` when unreadable.
#[must_use]
pub fn format_percent(value: Option<f32>, placeholder: &str) -> String {
    value
        .filter(|v| v.is_finite())
        .map_or_else(|| placeholder.to_owned(), |v| format!("{v:.1}%"))
}

/// How long ago `then_ms` was, relative to `now_ms`, in the active locale (R3).
#[must_use]
pub fn format_age(now_ms: u64, then_ms: u64, locale: Locale) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    match locale {
        Locale::Chinese => {
            if secs < 60 {
                format!("{secs} 秒前")
            } else if secs < 3600 {
                format!("{} 分钟前", secs / 60)
            } else {
                format!("{} 小时前", secs / 3600)
            }
        }
        Locale::English => {
            if secs < 60 {
                format!("{secs}s ago")
            } else if secs < 3600 {
                format!("{}m ago", secs / 60)
            } else {
                format!("{}h ago", secs / 3600)
            }
        }
    }
}

/// Formats a byte count into a compact human-readable string (e.g. `1.5 GiB`).
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

/// Formats a throughput rate in bytes/sec (`None` renders as `—`).
#[must_use]
pub fn format_rate(bytes_per_sec: Option<f64>) -> String {
    let Some(rate) = bytes_per_sec.filter(|v| v.is_finite() && *v >= 0.0) else {
        return "—".to_owned();
    };
    const UNITS: [&str; 4] = ["B/s", "KiB/s", "MiB/s", "GiB/s"];
    let mut value = rate;
    let mut idx = 0usize;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{value:.0} B/s")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[idx])
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

/// Formats an uptime duration in seconds in the active locale.
#[must_use]
pub fn format_uptime(secs: u64, locale: Locale) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    match locale {
        Locale::Chinese => {
            if days > 0 {
                format!("{days} 天 {hours} 小时 {mins} 分")
            } else if hours > 0 {
                format!("{hours} 小时 {mins} 分")
            } else {
                format!("{mins} 分钟")
            }
        }
        Locale::English => {
            if days > 0 {
                format!("{days}d {hours}h {mins}m")
            } else if hours > 0 {
                format!("{hours}h {mins}m")
            } else {
                format!("{mins}m")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_results_survive_refresh_but_cannot_modify_a_reconnected_session() {
        let mut center = MonitorCenter::default();
        let id = SessionId::new();
        let state = center.ensure(id, &MonitorPrefs::default());
        let first = state.connection_generation;
        state.process_action_busy = true;
        state.container_action_busy = true;
        state.service_action_busy = true;
        state.process_notice = Some((Tone::Positive, "old process".into()));
        state.container_notice = Some((Tone::Positive, "old container".into()));
        state.service_notice = Some((Tone::Positive, "old service".into()));
        state.begin_probe();
        state.select_tab(MonitorTab::Services);
        let state = center.action_state(id, first).expect("same connection");
        state.begin_restart(1_000);
        assert!(
            !state.process_action_busy
                && !state.container_action_busy
                && !state.service_action_busy
        );
        assert!(
            state.process_notice.is_none()
                && state.container_notice.is_none()
                && state.service_notice.is_none()
        );
        let second = state.connection_generation;
        state.service_action_busy = true;
        assert!(center.action_state(id, first).is_none());
        assert!(center.action_state(id, second).unwrap().service_action_busy);
        center.remove(id);
        assert!(center.action_state(id, second).is_none());
    }

    #[test]
    fn process_presets_rss_user_sort_and_ai_summary_redaction_work() {
        let mut state = SessionMonitorState::new(MonitorTab::Processes);
        state.apply_processes(vec![
            ProcessEntry {
                pid: 10,
                ppid: Some(1),
                user: "zoe".to_owned(),
                state: "S".to_owned(),
                cpu_percent: Some(1.0),
                mem_percent: Some(1.0),
                rss_kib: Some(1024),
                elapsed: Some("00:10".to_owned()),
                command: "idle".to_owned(),
                command_line: "idle --token sk-secret1234567890abcdef".to_owned(),
            },
            ProcessEntry {
                pid: 20,
                ppid: Some(1),
                user: "alice".to_owned(),
                state: "R".to_owned(),
                cpu_percent: Some(25.0),
                mem_percent: Some(4.0),
                rss_kib: Some(8192),
                elapsed: Some("01:00".to_owned()),
                command: "worker".to_owned(),
                command_line: "worker --run".to_owned(),
            },
            ProcessEntry {
                pid: 30,
                ppid: Some(1),
                user: "bob".to_owned(),
                state: "Z".to_owned(),
                cpu_percent: Some(0.0),
                mem_percent: Some(0.0),
                rss_kib: None,
                elapsed: Some("00:05".to_owned()),
                command: "defunct".to_owned(),
                command_line: "defunct".to_owned(),
            },
        ]);
        assert_eq!(state.process_state_counts(), (1, 1));

        state.toggle_process_sort(ProcessSortKey::Rss);
        let by_rss: Vec<u32> = state.filtered_processes().iter().map(|p| p.pid).collect();
        assert_eq!(by_rss, vec![20, 10, 30]);

        state.toggle_process_sort(ProcessSortKey::User);
        let by_user: Vec<u32> = state.filtered_processes().iter().map(|p| p.pid).collect();
        assert_eq!(by_user, vec![20, 30, 10]);

        state.process_filter_preset = ProcessFilterPreset::Running;
        assert_eq!(state.filtered_processes().len(), 1);
        state.process_filter_preset = ProcessFilterPreset::HighCpu;
        assert_eq!(state.filtered_processes().len(), 1);

        let summary = format_process_monitor_summary("prod-1", &state.processes[0]);
        assert!(!summary.contains("sk-secret1234567890abcdef"));
    }
}
