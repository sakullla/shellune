//! Monitoring of the machine Shellune runs on (R2).
//!
//! [`LocalMonitor`] samples this machine's resources and processes through `sysinfo`
//! and produces the same [`ResourceSnapshot`] and [`ProcessEntry`] types the SSH
//! probes produce, so one monitor view serves both. [`LocalContainerCli`] runs the
//! local `docker` or `podman` program directly (argv, never a shell, never `sudo`)
//! and reuses the shared container parsers.
//!
//! Nothing here writes files or asks for elevation. Every [`LocalMonitor`] method
//! blocks for a short, bounded time and is meant to run under `spawn_blocking`; the
//! container functions are async and kill their child process when dropped, so a
//! caller cancels one by dropping its future.
//!
//! Values the system does not let this process read are `None` (or empty text where
//! the shared type has no `None`), never a fabricated zero.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use portable_pty::CommandBuilder;
use shellune_core::monitor::{
    ContainerAction, ContainerEngine, ContainerEnginePreference, ContainerListing,
    ContainerLiveStats, ContainerMountSummary, ContainerOverview, ContainerPrivilege,
    ContainerRuntimeDetails, CpuCoreUsage, DEFAULT_ACTION_MAX_BYTES, DEFAULT_CONTAINER_MAX_BYTES,
    DEFAULT_CONTAINER_STATS_MAX_BYTES, DEFAULT_PORTS_MAX_BYTES, DEFAULT_SERVICES_MAX_BYTES,
    DiskIoRate, DiskMountUsage, ExtendedResourceSnapshot, HostSystemInfo, MemoryUsage,
    MonitorError, MonitorModuleStatus, NetInterfaceCounter, NetworkPortEntry, ProcessAction,
    ProcessEntry, ProcessPlatform, RawResourceSample, ResourceSnapshot, ServiceAction,
    ServiceManagerKind, ServicePrivilege, SwapUsage, SystemServiceOverview,
    classify_container_error, classify_service_action_error, compute_resource_snapshot,
    container_action_args, container_inspect_mounts_args, container_logs_args,
    container_overview_from_outputs, container_shell_args, container_stats_args, image_remove_args,
    is_sensitive_process, now_unix_ms, parse_container_mounts, parse_container_stats,
    sanitize_diagnostic, service_action_args,
};
#[cfg(target_os = "linux")]
use shellune_core::monitor::{
    DiskIoCounter, compute_disk_io_rates, parse_lsof_ports, parse_netstat_ports,
    parse_proc_diskstats, parse_ss_ports, parse_systemd_units,
};
#[cfg(target_os = "macos")]
use shellune_core::monitor::{parse_launchctl_list, parse_lsof_ports};
#[cfg(windows)]
use shellune_core::monitor::{parse_windows_netstat_ports, parse_windows_sc_query};
use sysinfo::{
    Disks, MemoryRefreshKind, Networks, Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate,
    System, UpdateKind, Users,
};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Samples this machine's resources and processes for the monitor panel (R2).
///
/// One instance keeps the long-lived `sysinfo` state that CPU and network rates are
/// computed from, so a caller should keep it for as long as it polls and may share it
/// (`Arc<LocalMonitor>`) between sessions; the state is behind a mutex.
pub struct LocalMonitor {
    state: Mutex<State>,
}

struct State {
    system: System,
    disks: Disks,
    networks: Networks,
    users: Users,
    /// The previous resource sample's network counters, the baseline rates use.
    previous_net: Option<RawResourceSample>,
    /// Whether global and per-core CPU usage have a baseline (the first reading is meaningless).
    cpu_primed: bool,
    /// Whether per-process CPU usage has a baseline.
    processes_primed: bool,
    /// Previous Linux `/proc/diskstats` snapshot for exact per-device I/O rates.
    #[cfg(target_os = "linux")]
    previous_disk_io: Option<(u64, Vec<DiskIoCounter>)>,
    /// Previous aggregate process disk I/O snapshot `(captured_at_ms, total_read, total_write)`.
    #[cfg(not(target_os = "linux"))]
    disk_io_baseline: Option<(u64, u64, u64)>,
}

impl Default for LocalMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LocalMonitor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalMonitor")
            .finish_non_exhaustive()
    }
}

impl LocalMonitor {
    /// A monitor with no baseline yet: the first resource sample has no CPU or network
    /// rates, and the first process sample has no CPU percentages.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                system: System::new(),
                disks: Disks::new(),
                networks: Networks::new(),
                users: Users::new(),
                previous_net: None,
                cpu_primed: false,
                processes_primed: false,
                #[cfg(target_os = "linux")]
                previous_disk_io: None,
                #[cfg(not(target_os = "linux"))]
                disk_io_baseline: None,
            }),
        }
    }

    /// The process-control family of this machine.
    #[must_use]
    pub const fn platform() -> ProcessPlatform {
        ProcessPlatform::current()
    }

    /// The process actions this machine supports, in display order.
    #[must_use]
    pub const fn process_actions() -> &'static [ProcessAction] {
        ProcessPlatform::current().process_actions()
    }

    /// Whether acting on `pid`/`name` deserves an extra warning: Shellune's own
    /// process, PID 0 or 1, or a system-critical process.
    #[must_use]
    pub fn is_sensitive_process(pid: u32, name: &str) -> bool {
        is_sensitive_process(pid, name, std::process::id())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while sampling leaves nothing half-written that matters: every
        // sample refreshes the state it reads.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Samples host identity, CPU, memory, swap, disks, and network rates.
    ///
    /// CPU percent and network rates are `None` on the first sample, and the load
    /// average is `None` on Windows, which has none.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::Unsupported`] on a platform `sysinfo` cannot read.
    pub fn sample_resources(&self) -> Result<ResourceSnapshot, MonitorError> {
        ensure_supported()?;
        let mut guard = self.lock();
        let (snapshot, _) = sample_base_resources(&mut guard);
        Ok(snapshot)
    }

    /// Samples aggregate resources together with per-core CPU usage and OS-appropriate
    /// block-device/system disk I/O throughput wrapped in isolated [`MonitorModuleStatus`]
    /// containers (R9).
    ///
    /// Per-core CPU percentages and disk I/O throughput rates are `None` on the first sample
    /// (never fabricated zeroes). When disk I/O counters are unavailable or restricted by the
    /// OS, `disk_io` returns [`MonitorModuleStatus::Unavailable`] while the rest of the
    /// snapshot remains usable.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::Unsupported`] on a platform `sysinfo` cannot read.
    pub fn sample_resources_extended(&self) -> Result<ExtendedResourceSnapshot, MonitorError> {
        ensure_supported()?;
        let mut guard = self.lock();
        let (base, cpu_was_primed) = sample_base_resources(&mut guard);
        let cpu_cores = sample_per_core_cpu(&guard.system, cpu_was_primed);
        let disk_io = sample_local_disk_io(&mut guard, base.captured_at_ms);
        Ok(ExtendedResourceSnapshot {
            base,
            cpu_cores,
            disk_io,
        })
    }

    /// Returns a best-effort `PID -> process name` lookup map from `sysinfo`, used to
    /// enrich listening port rows on platforms whose port tool omits process names (Windows).
    #[must_use]
    pub fn process_name_map(&self) -> HashMap<u32, String> {
        let mut guard = self.lock();
        guard
            .system
            .refresh_processes_specifics(ProcessesToUpdate::All, ProcessRefreshKind::new());
        guard
            .system
            .processes()
            .iter()
            .map(|(pid, proc)| (pid.as_u32(), proc.name().to_string_lossy().into_owned()))
            .collect()
    }

    /// Probes local listening ports/connections and enriches any PID-only rows with readable
    /// process names from this [`LocalMonitor`] instance (R9).
    pub async fn probe_ports(
        &self,
        timeout: Duration,
    ) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
        let mut status = probe_local_ports(timeout).await;
        if let MonitorModuleStatus::Available(ref mut entries) = status {
            let needs_names = entries
                .iter()
                .any(|entry| entry.pid.is_some() && entry.process_name.is_none());
            if needs_names {
                let names = self.process_name_map();
                for entry in entries.iter_mut() {
                    if entry.process_name.is_none()
                        && let Some(pid) = entry.pid
                        && let Some(name) = names.get(&pid)
                        && !name.is_empty()
                    {
                        entry.process_name = Some(name.clone());
                    }
                }
            }
        }
        status
    }

    /// Lists every process this account can see, sorted by PID.
    ///
    /// CPU percentages are `None` on the first sample; CPU, memory, user, and elapsed
    /// time are `None` (or empty) for processes the system does not let this account
    /// read, rather than the zeroes `sysinfo` substitutes.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::Unsupported`] on a platform `sysinfo` cannot read.
    pub fn sample_processes(&self) -> Result<Vec<ProcessEntry>, MonitorError> {
        ensure_supported()?;
        let mut guard = self.lock();
        let state = &mut *guard;

        state
            .system
            .refresh_memory_specifics(MemoryRefreshKind::new().with_ram());
        state.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            ProcessRefreshKind::new()
                .with_cpu()
                .with_memory()
                .with_user(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::OnlyIfNotSet)
                .with_exe(UpdateKind::OnlyIfNotSet),
        );
        let cpu_primed = state.processes_primed;
        state.processes_primed = true;

        let total_memory = state.system.total_memory();
        let mut users_refreshed = false;
        let mut entries = Vec::with_capacity(state.system.processes().len());
        for (pid, process) in state.system.processes() {
            let user = match process.user_id() {
                Some(uid) => {
                    if state.users.get_user_by_id(uid).is_none() && !users_refreshed {
                        state.users.refresh_list();
                        users_refreshed = true;
                    }
                    state.users.get_user_by_id(uid).map_or_else(
                        // The account has no name this process can resolve; `ps`
                        // shows the numeric id in the same case.
                        || std::ops::Deref::deref(uid).to_string(),
                        |user| user.name().to_owned(),
                    )
                }
                None => String::new(),
            };
            let name = process.name().to_string_lossy().into_owned();
            let rss = process.memory();
            let resident = (rss > 0).then_some(rss);
            entries.push(ProcessEntry {
                pid: pid.as_u32(),
                ppid: process.parent().map(Pid::as_u32),
                user,
                state: status_code(process.status()),
                cpu_percent: if cpu_primed && cpu_is_readable(resident, process.start_time()) {
                    finite_percent(process.cpu_usage())
                } else {
                    None
                },
                mem_percent: resident.and_then(|bytes| percent(bytes, total_memory)),
                rss_kib: resident.map(|bytes| bytes / 1024),
                elapsed: (process.start_time() > 0).then(|| format_elapsed(process.run_time())),
                command_line: command_line(process.cmd(), process.exe(), &name),
                command: name,
            });
        }
        entries.sort_by_key(|entry| entry.pid);
        Ok(entries)
    }

    /// Applies `action` to the local process `pid`.
    ///
    /// POSIX sends the signal; Windows ends the process. An action the platform does
    /// not offer (see [`Self::process_actions`]) is refused.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::InvalidArgument`] for PID 0 or an action this platform
    /// lacks, and [`MonitorError::CommandFailed`] when the process is gone or the
    /// system refuses (for example another user's process).
    pub fn send_process_action(&self, pid: u32, action: ProcessAction) -> Result<(), MonitorError> {
        if pid == 0 {
            return Err(MonitorError::InvalidArgument(
                "PID must be a positive integer".to_owned(),
            ));
        }
        if !Self::platform().supports(action) {
            return Err(MonitorError::InvalidArgument(format!(
                "{action:?} is not available on this platform"
            )));
        }
        self.apply_action(pid, action)
    }

    #[cfg(unix)]
    fn apply_action(&self, pid: u32, action: ProcessAction) -> Result<(), MonitorError> {
        use shellune_core::monitor::ProcessSignal;

        let ProcessAction::Signal(signal) = action else {
            return Err(MonitorError::InvalidArgument(
                "only signals are available on this platform".to_owned(),
            ));
        };
        let raw_pid = libc::pid_t::try_from(pid)
            .map_err(|_| MonitorError::InvalidArgument(format!("PID {pid} is out of range")))?;
        let number = match signal {
            ProcessSignal::Term => libc::SIGTERM,
            ProcessSignal::Hup => libc::SIGHUP,
            ProcessSignal::Stop => libc::SIGSTOP,
            ProcessSignal::Cont => libc::SIGCONT,
            ProcessSignal::Kill => libc::SIGKILL,
        };
        // SAFETY: `kill` takes plain integers and has no memory effects; `raw_pid` is
        // positive, so it addresses exactly one process and never a process group.
        let result = unsafe { libc::kill(raw_pid, number) };
        if result == 0 {
            Ok(())
        } else {
            let error = std::io::Error::last_os_error();
            Err(MonitorError::CommandFailed {
                detail: format!("kill -{} {pid} failed: {error}", signal.name()),
            })
        }
    }

    #[cfg(not(unix))]
    fn apply_action(&self, pid: u32, action: ProcessAction) -> Result<(), MonitorError> {
        if action != ProcessAction::Terminate {
            return Err(MonitorError::InvalidArgument(
                "only ending a process is available on this platform".to_owned(),
            ));
        }
        let target = Pid::from_u32(pid);
        let mut guard = self.lock();
        guard.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[target]),
            ProcessRefreshKind::new(),
        );
        let Some(process) = guard.system.process(target) else {
            return Err(MonitorError::CommandFailed {
                detail: format!("process {pid} no longer exists"),
            });
        };
        if process.kill() {
            Ok(())
        } else {
            Err(MonitorError::CommandFailed {
                detail: format!("ending process {pid} was refused"),
            })
        }
    }
}

fn sample_base_resources(state: &mut State) -> (ResourceSnapshot, bool) {
    state.system.refresh_cpu_usage();
    state
        .system
        .refresh_memory_specifics(MemoryRefreshKind::new().with_ram().with_swap());
    state.disks.refresh_list();
    state.networks.refresh_list();
    let captured_at_ms = now_unix_ms();

    let cpu_was_primed = state.cpu_primed;
    let cpu_percent = if cpu_was_primed {
        finite_percent(state.system.global_cpu_usage())
    } else {
        None
    };
    state.cpu_primed = true;

    let raw = RawResourceSample {
        captured_at_ms,
        host: host_info(&state.system),
        cpu: None,
        memory: memory_usage(&state.system),
        swap: swap_usage(&state.system),
        disks: disk_usage(&state.disks),
        net: net_counters(&state.networks),
    };
    let mut snapshot = compute_resource_snapshot(state.previous_net.as_ref(), &raw);
    snapshot.cpu_percent = cpu_percent;
    state.previous_net = Some(raw);
    (snapshot, cpu_was_primed)
}

fn sample_per_core_cpu(
    system: &System,
    cpu_was_primed: bool,
) -> MonitorModuleStatus<Vec<CpuCoreUsage>> {
    let cpus = system.cpus();
    if cpus.is_empty() {
        return MonitorModuleStatus::unavailable(
            "per-core CPU counters are unavailable on this machine",
        );
    }
    let usages = cpus
        .iter()
        .enumerate()
        .map(|(idx, cpu)| CpuCoreUsage {
            core_index: u32::try_from(idx).unwrap_or(u32::MAX),
            label: format!("cpu{idx}"),
            usage_percent: if cpu_was_primed {
                finite_percent(cpu.cpu_usage())
            } else {
                None
            },
            user_percent: None,
            system_percent: None,
            iowait_percent: None,
        })
        .collect();
    MonitorModuleStatus::Available(usages)
}

#[cfg(target_os = "linux")]
fn sample_local_disk_io(
    state: &mut State,
    captured_at_ms: u64,
) -> MonitorModuleStatus<Vec<DiskIoRate>> {
    let Ok(text) = std::fs::read_to_string("/proc/diskstats") else {
        state.previous_disk_io = None;
        return MonitorModuleStatus::unavailable(
            "block-device disk I/O counters (/proc/diskstats) could not be read",
        );
    };
    let counters = parse_proc_diskstats(&text);
    if counters.is_empty() {
        state.previous_disk_io = None;
        return MonitorModuleStatus::unavailable(
            "no block-device disk I/O counters were reported in /proc/diskstats",
        );
    }
    let status = MonitorModuleStatus::Available(counters.clone());
    let rates = compute_disk_io_rates(
        state
            .previous_disk_io
            .as_ref()
            .map(|(ts, prev)| (*ts, prev.as_slice())),
        captured_at_ms,
        &status,
    );
    state.previous_disk_io = Some((captured_at_ms, counters));
    rates
}

/// On Windows and macOS, `sysinfo` exposes per-process disk I/O deltas without requiring
/// elevation or external tools. We aggregate readable process I/O deltas into a single
/// `"system"` device entry, degrading to `Unavailable` when the OS exposes no readable
/// disk I/O counters at all.
#[cfg(not(target_os = "linux"))]
fn sample_local_disk_io(
    state: &mut State,
    captured_at_ms: u64,
) -> MonitorModuleStatus<Vec<DiskIoRate>> {
    state.system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        ProcessRefreshKind::new().with_disk_usage(),
    );
    let mut delta_read = 0_u64;
    let mut delta_write = 0_u64;
    let mut total_visible_read = 0_u64;
    let mut total_visible_write = 0_u64;
    for process in state.system.processes().values() {
        let usage = process.disk_usage();
        delta_read = delta_read.saturating_add(usage.read_bytes);
        delta_write = delta_write.saturating_add(usage.written_bytes);
        total_visible_read = total_visible_read.saturating_add(usage.total_read_bytes);
        total_visible_write = total_visible_write.saturating_add(usage.total_written_bytes);
    }
    if total_visible_read == 0 && total_visible_write == 0 && state.disk_io_baseline.is_none() {
        return MonitorModuleStatus::unavailable(
            "disk I/O counters are unavailable for this account on this platform",
        );
    }
    let rate = match state.disk_io_baseline {
        None => {
            state.disk_io_baseline =
                Some((captured_at_ms, total_visible_read, total_visible_write));
            DiskIoRate {
                device: "system".to_owned(),
                read_bytes_total: total_visible_read,
                write_bytes_total: total_visible_write,
                read_bytes_per_sec: None,
                write_bytes_per_sec: None,
                busy_percent: None,
                active: false,
            }
        }
        Some((prev_ts, prev_read_total, prev_write_total)) => {
            let new_read_total = prev_read_total.saturating_add(delta_read);
            let new_write_total = prev_write_total.saturating_add(delta_write);
            state.disk_io_baseline = Some((captured_at_ms, new_read_total, new_write_total));
            let elapsed_secs = captured_at_ms
                .checked_sub(prev_ts)
                .filter(|&ms| ms > 0)
                .map(|ms| ms as f64 / 1_000.0);
            let (read_bytes_per_sec, write_bytes_per_sec) = match elapsed_secs {
                Some(secs) => (
                    Some(delta_read as f64 / secs),
                    Some(delta_write as f64 / secs),
                ),
                None => (None, None),
            };
            DiskIoRate {
                device: "system".to_owned(),
                read_bytes_total: new_read_total,
                write_bytes_total: new_write_total,
                read_bytes_per_sec,
                write_bytes_per_sec,
                busy_percent: None,
                active: delta_read > 0 || delta_write > 0,
            }
        }
    };
    MonitorModuleStatus::Available(vec![rate])
}

fn ensure_supported() -> Result<(), MonitorError> {
    if sysinfo::IS_SUPPORTED_SYSTEM {
        Ok(())
    } else {
        Err(MonitorError::Unsupported(
            "this operating system does not expose system metrics".to_owned(),
        ))
    }
}

fn host_info(system: &System) -> HostSystemInfo {
    let os_name =
        System::long_os_version().or_else(|| match (System::name(), System::os_version()) {
            (Some(name), Some(version)) => Some(format!("{name} {version}")),
            (name, _) => name,
        });
    let kernel = System::kernel_version().map(|version| format!("{} {version}", kernel_family()));
    let arch = System::cpu_arch()
        .filter(|arch| !arch.is_empty())
        .or_else(|| Some(std::env::consts::ARCH.to_owned()));
    let uptime = System::uptime();
    let load_avg = if ProcessPlatform::current().has_load_average() {
        let load = System::load_average();
        Some([load.one as f32, load.five as f32, load.fifteen as f32])
    } else {
        None
    };
    let cpu_cores = u32::try_from(system.cpus().len())
        .ok()
        .filter(|&count| count > 0);
    HostSystemInfo {
        hostname: System::host_name().filter(|name| !name.is_empty()),
        os_name,
        kernel,
        arch,
        uptime_secs: (uptime > 0).then_some(uptime),
        load_avg,
        cpu_cores,
    }
}

const fn kernel_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Darwin"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(windows) {
        "Windows NT"
    } else {
        std::env::consts::OS
    }
}

fn percent(part: u64, total: u64) -> Option<f32> {
    if total == 0 {
        return None;
    }
    Some(((part as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

/// Whether `sysinfo` actually read this process's CPU times, or substituted zeroes.
///
/// On macOS and Windows, CPU times and resident memory come from the same task
/// info or process handle. When the system denies it, both read as zero, so a
/// missing resident size means the CPU figure is fabricated. On Linux, CPU times
/// and the start time both come from `/proc/<pid>/stat`, and kernel threads have
/// no resident memory but real CPU times.
fn cpu_is_readable(resident: Option<u64>, start_time: u64) -> bool {
    if cfg!(target_os = "linux") {
        start_time > 0
    } else {
        resident.is_some() && start_time > 0
    }
}

fn finite_percent(value: f32) -> Option<f32> {
    (value.is_finite() && value >= 0.0).then_some(value)
}

/// The macOS page counts Activity Monitor's memory figures are made of.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MacPageCounts {
    internal: u64,
    external: u64,
    purgeable: u64,
    wired: u64,
    compressor: u64,
}

/// Memory as Activity Monitor counts it (R5): used is app memory (internal less
/// purgeable) plus wired plus compressed, cached is file-backed plus purgeable, and
/// available is whatever is not used.
#[cfg(any(target_os = "macos", test))]
fn mac_memory_usage(total: u64, page_size: u64, pages: MacPageCounts) -> Option<MemoryUsage> {
    if total == 0 || page_size == 0 {
        return None;
    }
    let used = pages
        .internal
        .saturating_sub(pages.purgeable)
        .saturating_add(pages.wired)
        .saturating_add(pages.compressor)
        .saturating_mul(page_size)
        .min(total);
    let available = total - used;
    let cached = pages
        .external
        .saturating_add(pages.purgeable)
        .saturating_mul(page_size)
        .min(available);
    Some(MemoryUsage {
        total_bytes: total,
        used_bytes: used,
        available_bytes: available,
        cached_bytes: Some(cached),
        usage_percent: percent(used, total)?,
    })
}

/// Reads the kernel's page counts, or `None` when the call fails.
#[cfg(target_os = "macos")]
fn read_mac_page_counts() -> Option<MacPageCounts> {
    // Every `mach_host_self` call adds a reference to the port right, so one is kept
    // for the life of the process instead of taking another on each sample.
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    let host = *HOST.get_or_init(|| {
        // SAFETY: takes no arguments and only returns a port name owned by this task.
        #[allow(deprecated)] // libc points to `mach2`; one call does not merit a dependency.
        unsafe {
            libc::mach_host_self()
        }
    });
    let mut stats = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `stats` is writable for `count` integers, the size the constant states
    // for this struct, and the kernel writes at most `count` of them.
    let result = unsafe {
        libc::host_statistics64(
            host,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast::<libc::integer_t>(),
            &raw mut count,
        )
    };
    // A kernel that returns a shorter revision leaves the later fields zero, which
    // must not be read as real counts.
    let needed = std::mem::offset_of!(
        libc::vm_statistics64,
        total_uncompressed_pages_in_compressor
    ) / size_of::<libc::integer_t>();
    if result != libc::KERN_SUCCESS || (count as usize) < needed {
        return None;
    }
    // SAFETY: the struct holds only integers and was zeroed before the call, so every
    // byte is initialized whatever length the kernel wrote.
    let stats = unsafe { stats.assume_init() };
    Some(MacPageCounts {
        internal: u64::from(stats.internal_page_count),
        external: u64::from(stats.external_page_count),
        purgeable: u64::from(stats.purgeable_count),
        wired: u64::from(stats.wire_count),
        compressor: u64::from(stats.compressor_page_count),
    })
}

/// `sysinfo` subtracts compressed pages from its available figure, which reaches zero
/// on a machine that compresses a lot, and keeps its old values when a read fails. Only
/// the installed memory size, which never changes, is taken from it here.
#[cfg(target_os = "macos")]
fn memory_usage(system: &System) -> Option<MemoryUsage> {
    // SAFETY: `sysconf` takes a plain integer and has no memory effects.
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    mac_memory_usage(system.total_memory(), page_size, read_mac_page_counts()?)
}

#[cfg(not(target_os = "macos"))]
fn memory_usage(system: &System) -> Option<MemoryUsage> {
    let total = system.total_memory();
    if total == 0 {
        return None;
    }
    let available = system.available_memory().min(total);
    let used = total - available;
    Some(MemoryUsage {
        total_bytes: total,
        used_bytes: used,
        available_bytes: available,
        cached_bytes: None,
        usage_percent: percent(used, total)?,
    })
}

fn swap_usage(system: &System) -> Option<SwapUsage> {
    let total = system.total_swap();
    if total == 0 {
        return None;
    }
    let used = system.used_swap().min(total);
    Some(SwapUsage {
        total_bytes: total,
        used_bytes: used,
        usage_percent: percent(used, total)?,
    })
}

fn disk_usage(disks: &Disks) -> Vec<DiskMountUsage> {
    let mut seen = std::collections::HashSet::new();
    let mut usages = Vec::new();
    for disk in disks.list() {
        let total = disk.total_space();
        if total == 0 {
            continue;
        }
        let mount_point = disk.mount_point().to_string_lossy().into_owned();
        if !seen.insert(mount_point.clone()) {
            continue;
        }
        let available = disk.available_space().min(total);
        let used = total - available;
        let name = disk.name().to_string_lossy().into_owned();
        let filesystem = if name.is_empty() {
            disk.file_system().to_string_lossy().into_owned()
        } else {
            name
        };
        usages.push(DiskMountUsage {
            filesystem,
            mount_point,
            total_bytes: total,
            used_bytes: used,
            available_bytes: available,
            usage_percent: percent(used, total).unwrap_or_default(),
        });
    }
    usages.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    usages
}

fn net_counters(networks: &Networks) -> Vec<NetInterfaceCounter> {
    let mut counters: Vec<NetInterfaceCounter> = networks
        .list()
        .iter()
        .map(|(name, data)| NetInterfaceCounter {
            name: name.clone(),
            rx_bytes: data.total_received(),
            tx_bytes: data.total_transmitted(),
        })
        .collect();
    counters.sort_by(|a, b| a.name.cmp(&b.name));
    counters
}

/// The `ps`-style state code, so local and remote rows read alike.
fn status_code(status: ProcessStatus) -> String {
    if cfg!(windows) {
        // Windows reports every process as running; showing that would be invented.
        return String::new();
    }
    let code = match status {
        ProcessStatus::Run => "R",
        ProcessStatus::Sleep => "S",
        ProcessStatus::Idle => "I",
        ProcessStatus::Stop => "T",
        ProcessStatus::Zombie => "Z",
        ProcessStatus::Tracing => "t",
        ProcessStatus::Dead => "X",
        ProcessStatus::UninterruptibleDiskSleep => "D",
        ProcessStatus::Wakekill => "K",
        ProcessStatus::Waking => "W",
        ProcessStatus::Parked => "P",
        ProcessStatus::LockBlocked => "L",
        ProcessStatus::Unknown(_) => "",
    };
    code.to_owned()
}

/// Formats seconds as `ps` `etime` does: `mm:ss`, `hh:mm:ss`, or `d-hh:mm:ss`.
fn format_elapsed(total_secs: u64) -> String {
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    if days > 0 {
        format!("{days}-{hours:02}:{minutes:02}:{seconds:02}")
    } else if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// The full command line, or the executable path, or the name when the system
/// hides the arguments (another user's process, a kernel thread).
fn command_line(cmd: &[OsString], exe: Option<&Path>, name: &str) -> String {
    let joined = cmd
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let joined = joined.trim();
    if !joined.is_empty() {
        return joined.to_owned();
    }
    match exe {
        Some(path) if !path.as_os_str().is_empty() => path.to_string_lossy().into_owned(),
        _ => name.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Local containers (Docker / Podman)
// ---------------------------------------------------------------------------

/// A container engine program on this machine, run directly with an argv (R2).
///
/// Always runs as the current user: no `sudo`, no elevation, no shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalContainerCli {
    engine: ContainerEngine,
    program: PathBuf,
}

/// A container command to run in a new local terminal tab (logs, shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalContainerCommand {
    /// The engine program (resolved path).
    pub program: PathBuf,
    /// Arguments after the program.
    pub args: Vec<String>,
}

impl LocalContainerCommand {
    /// The command as a PTY command for [`crate::pty::LocalSession::spawn_command`].
    #[must_use]
    pub fn to_command_builder(&self) -> CommandBuilder {
        let mut command = CommandBuilder::new(&self.program);
        command.args(&self.args);
        command
    }

    /// The program followed by its arguments.
    #[must_use]
    pub fn argv(&self) -> Vec<OsString> {
        std::iter::once(self.program.clone().into_os_string())
            .chain(self.args.iter().map(OsString::from))
            .collect()
    }
}

/// Directories a GUI-launched process may not have on `PATH` but where container CLIs
/// are installed (Docker Desktop, Homebrew, the Podman installer).
const EXTRA_CONTAINER_DIRS: &[&str] = if cfg!(target_os = "macos") {
    &[
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/Applications/Docker.app/Contents/Resources/bin",
        "/opt/podman/bin",
    ]
} else if cfg!(unix) {
    &["/usr/local/bin", "/usr/bin"]
} else {
    &[]
};

fn find_engine(engine: ContainerEngine) -> Option<PathBuf> {
    let program = engine.cli_name();
    crate::shell::search_path(program).or_else(|| {
        EXTRA_CONTAINER_DIRS
            .iter()
            .map(|directory| Path::new(directory).join(program))
            .find(|candidate| candidate.is_file())
    })
}

impl LocalContainerCli {
    /// Finds the engine `preference` asks for on this machine (`Auto`: Docker first,
    /// then Podman).
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::EngineNotFound`] when no matching program is installed.
    pub fn detect(preference: ContainerEnginePreference) -> Result<Self, MonitorError> {
        let candidates: &[ContainerEngine] = match preference {
            ContainerEnginePreference::Auto => &[ContainerEngine::Docker, ContainerEngine::Podman],
            ContainerEnginePreference::Docker => &[ContainerEngine::Docker],
            ContainerEnginePreference::Podman => &[ContainerEngine::Podman],
        };
        candidates
            .iter()
            .find_map(|engine| {
                find_engine(*engine).map(|program| Self {
                    engine: *engine,
                    program,
                })
            })
            .ok_or(MonitorError::EngineNotFound { preference })
    }

    /// An engine at an explicit program path (or bare name looked up on `PATH`).
    #[must_use]
    pub fn with_program(engine: ContainerEngine, program: impl Into<PathBuf>) -> Self {
        Self {
            engine,
            program: program.into(),
        }
    }

    /// The engine.
    #[must_use]
    pub const fn engine(&self) -> ContainerEngine {
        self.engine
    }

    /// The program run for the engine.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }

    const fn preference(&self) -> ContainerEnginePreference {
        match self.engine {
            ContainerEngine::Docker => ContainerEnginePreference::Docker,
            ContainerEngine::Podman => ContainerEnginePreference::Podman,
        }
    }

    /// Lists containers, images, networks, and volumes.
    ///
    /// The container listing decides the outcome; a failing image, network, or volume
    /// listing leaves that list empty, as the remote probe does.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::EngineNotFound`] when the program cannot be started,
    /// [`MonitorError::DaemonUnavailable`] when the engine's daemon (Docker Desktop,
    /// the Podman machine) is not running, [`MonitorError::PermissionDenied`] when the
    /// account may not use it, or [`MonitorError::CommandFailed`] otherwise, including
    /// a timeout.
    pub async fn overview(&self, timeout: Duration) -> Result<ContainerOverview, MonitorError> {
        let [containers, images, networks, volumes] = ContainerListing::ALL;
        let (containers, images, networks, volumes) = tokio::join!(
            self.run_listing(containers, timeout),
            self.run_listing(images, timeout),
            self.run_listing(networks, timeout),
            self.run_listing(volumes, timeout),
        );
        let containers = containers?;
        let optional = |output: Result<String, MonitorError>| output.ok();
        container_overview_from_outputs(
            self.engine,
            ContainerPrivilege::CurrentUser,
            &containers,
            optional(images).as_deref(),
            optional(networks).as_deref(),
            optional(volumes).as_deref(),
        )
    }

    async fn run_listing(
        &self,
        listing: ContainerListing,
        timeout: Duration,
    ) -> Result<String, MonitorError> {
        let output = self
            .run(listing.args(), timeout, DEFAULT_CONTAINER_MAX_BYTES)
            .await?;
        let mut stdout = output.stdout;
        if output.stdout_truncated {
            // One JSON record per line: a cut-off last record is dropped, not parsed.
            let keep = stdout.iter().rposition(|byte| *byte == b'\n').unwrap_or(0);
            stdout.truncate(keep);
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    /// Starts, stops, restarts, kills, or removes a container.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::InvalidArgument`] for an invalid identifier, or the
    /// errors [`Self::overview`] documents.
    pub async fn run_action(
        &self,
        action: ContainerAction,
        container_id: &str,
        timeout: Duration,
    ) -> Result<(), MonitorError> {
        let args = container_action_args(action, container_id)?;
        self.run(&args, timeout, DEFAULT_ACTION_MAX_BYTES)
            .await
            .map(drop)
    }

    /// Removes an image (`rmi`).
    ///
    /// # Errors
    ///
    /// As [`Self::run_action`].
    pub async fn remove_image(
        &self,
        image_id: &str,
        timeout: Duration,
    ) -> Result<(), MonitorError> {
        let args = image_remove_args(image_id)?;
        self.run(&args, timeout, DEFAULT_ACTION_MAX_BYTES)
            .await
            .map(drop)
    }

    /// Captures one non-streaming live stats snapshot (`stats --no-stream`) for running
    /// containers, isolated into [`MonitorModuleStatus`] (R9).
    pub async fn stats(&self, timeout: Duration) -> MonitorModuleStatus<Vec<ContainerLiveStats>> {
        match self
            .run(
                container_stats_args(),
                timeout,
                DEFAULT_CONTAINER_STATS_MAX_BYTES,
            )
            .await
        {
            Ok(mut output) => {
                if output.stdout_truncated {
                    let keep = output
                        .stdout
                        .iter()
                        .rposition(|byte| *byte == b'\n')
                        .unwrap_or(0);
                    output.stdout.truncate(keep);
                }
                let text = String::from_utf8_lossy(&output.stdout);
                match parse_container_stats(&text) {
                    Ok(stats) => MonitorModuleStatus::Available(stats),
                    Err(error) => MonitorModuleStatus::from_monitor_error(&error),
                }
            }
            Err(error) => MonitorModuleStatus::from_monitor_error(&error),
        }
    }

    /// Inspects mount summaries for `container_ids` via direct argv, isolated into
    /// [`MonitorModuleStatus`] (R9).
    pub async fn inspect_mounts(
        &self,
        container_ids: &[&str],
        timeout: Duration,
    ) -> MonitorModuleStatus<HashMap<String, Vec<ContainerMountSummary>>> {
        if container_ids.is_empty() {
            return MonitorModuleStatus::Available(HashMap::new());
        }
        let args = match container_inspect_mounts_args(container_ids) {
            Ok(args) => args,
            Err(error) => return MonitorModuleStatus::from_monitor_error(&error),
        };
        match self
            .run(&args, timeout, DEFAULT_CONTAINER_STATS_MAX_BYTES)
            .await
        {
            Ok(mut output) => {
                if output.stdout_truncated {
                    let keep = output
                        .stdout
                        .iter()
                        .rposition(|byte| *byte == b'\n')
                        .unwrap_or(0);
                    output.stdout.truncate(keep);
                }
                let text = String::from_utf8_lossy(&output.stdout);
                match parse_container_mounts(&text) {
                    Ok(mounts) => MonitorModuleStatus::Available(mounts),
                    Err(error) => MonitorModuleStatus::from_monitor_error(&error),
                }
            }
            Err(error) => MonitorModuleStatus::from_monitor_error(&error),
        }
    }

    /// Concurrently collects optional live stats and mount summaries, isolating each sub-probe
    /// so failures never break the base container listing (R9).
    pub async fn runtime_details(
        &self,
        container_ids: &[&str],
        timeout: Duration,
    ) -> ContainerRuntimeDetails {
        let (stats, mounts) = tokio::join!(
            self.stats(timeout),
            self.inspect_mounts(container_ids, timeout),
        );
        ContainerRuntimeDetails { stats, mounts }
    }

    /// The command that shows a container's logs in a new local terminal.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::InvalidArgument`] for an invalid identifier.
    pub fn logs_command(
        &self,
        container_id: &str,
        tail: u32,
        follow: bool,
    ) -> Result<LocalContainerCommand, MonitorError> {
        Ok(LocalContainerCommand {
            program: self.program.clone(),
            args: container_logs_args(container_id, tail, follow)?,
        })
    }

    /// The command that opens a shell inside a container in a new local terminal.
    ///
    /// # Errors
    ///
    /// Returns [`MonitorError::InvalidArgument`] for an invalid identifier or shell.
    pub fn shell_command(
        &self,
        container_id: &str,
        shell: Option<&str>,
    ) -> Result<LocalContainerCommand, MonitorError> {
        Ok(LocalContainerCommand {
            program: self.program.clone(),
            args: container_shell_args(container_id, shell)?,
        })
    }

    async fn run<S: AsRef<str>>(
        &self,
        args: &[S],
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<CapturedOutput, MonitorError> {
        let label = format!(
            "{} {}",
            self.engine.cli_name(),
            args.first().map_or("", AsRef::as_ref)
        );
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(args.iter().map(AsRef::as_ref))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW: a console program started from the GUI must not
            // flash a console window.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                MonitorError::EngineNotFound {
                    preference: self.preference(),
                }
            } else {
                MonitorError::CommandFailed {
                    detail: format!("{label} could not start: {error}"),
                }
            }
        })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let run = async {
            let ((stdout, stdout_truncated), (stderr, _)) = tokio::join!(
                read_capped(stdout, max_bytes),
                read_capped(stderr, max_bytes)
            );
            let status = child.wait().await;
            (status, stdout, stdout_truncated, stderr)
        };
        let Ok((status, stdout, stdout_truncated, stderr)) =
            tokio::time::timeout(timeout, run).await
        else {
            // Dropping `run` drops the child, which kills it (`kill_on_drop`).
            return Err(MonitorError::CommandFailed {
                detail: format!("{label} timed out after {} ms", timeout.as_millis()),
            });
        };
        let status = status.map_err(|error| MonitorError::CommandFailed {
            detail: format!("{label} failed: {error}"),
        })?;
        if status.success() {
            return Ok(CapturedOutput {
                stdout,
                stdout_truncated,
            });
        }
        let diagnostic = sanitize_diagnostic(
            &String::from_utf8_lossy(&stderr),
            &String::from_utf8_lossy(&stdout),
        );
        let diagnostic = if diagnostic.is_empty() {
            format!("{label} exited with {status}")
        } else {
            diagnostic
        };
        Err(classify_container_error(
            self.engine,
            ContainerPrivilege::CurrentUser,
            &diagnostic,
        ))
    }
}

/// Finds the local engine and lists its containers, images, networks, and volumes.
///
/// # Errors
///
/// As [`LocalContainerCli::detect`] and [`LocalContainerCli::overview`].
pub async fn probe_local_containers(
    preference: ContainerEnginePreference,
    timeout: Duration,
) -> Result<ContainerOverview, MonitorError> {
    LocalContainerCli::detect(preference)?
        .overview(timeout)
        .await
}

/// Finds the local container engine and probes live stats and mount summaries with
/// isolated [`MonitorModuleStatus`] degradation when the engine or daemon is absent (R9).
pub async fn probe_local_container_runtime_details(
    preference: ContainerEnginePreference,
    container_ids: &[&str],
    timeout: Duration,
) -> ContainerRuntimeDetails {
    match LocalContainerCli::detect(preference) {
        Ok(cli) => cli.runtime_details(container_ids, timeout).await,
        Err(error) => ContainerRuntimeDetails {
            stats: MonitorModuleStatus::from_monitor_error(&error),
            mounts: MonitorModuleStatus::from_monitor_error(&error),
        },
    }
}

// ---------------------------------------------------------------------------
// Local Listening Ports & System Services (Direct Argv, Read-Only) (R9)
// ---------------------------------------------------------------------------

enum ArgvOutcome {
    Success(CapturedOutput),
    NotFound,
    PermissionDenied(String),
    Exited {
        code: Option<i32>,
        output: CapturedOutput,
        stderr_empty: bool,
        detail: String,
    },
    Failed(String),
    TimedOut,
}

async fn run_readonly_argv(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    max_bytes: usize,
) -> ArgvOutcome {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for &(key, val) in envs {
        command.env(key, val);
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: never flash a console window from the GUI.
        command.creation_flags(0x0800_0000);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ArgvOutcome::NotFound;
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return ArgvOutcome::PermissionDenied(error.to_string());
        }
        Err(error) => return ArgvOutcome::Failed(error.to_string()),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let run = async {
        let ((stdout, stdout_truncated), (stderr, _)) = tokio::join!(
            read_capped(stdout, max_bytes),
            read_capped(stderr, max_bytes),
        );
        let status = child.wait().await;
        (status, stdout, stdout_truncated, stderr)
    };
    let Ok((status, stdout, stdout_truncated, stderr)) = tokio::time::timeout(timeout, run).await
    else {
        return ArgvOutcome::TimedOut;
    };
    let Ok(status) = status else {
        return ArgvOutcome::Failed("failed to collect child exit status".to_owned());
    };
    if status.success() {
        return ArgvOutcome::Success(CapturedOutput {
            stdout,
            stdout_truncated,
        });
    }
    let diag = sanitize_diagnostic(&decode_os_stdout(&stderr), &decode_os_stdout(&stdout));
    let lower = diag.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
    {
        ArgvOutcome::PermissionDenied(diag)
    } else {
        let stderr_empty = stderr.iter().all(u8::is_ascii_whitespace);
        let detail = if diag.is_empty() {
            format!("exited with {status}")
        } else {
            diag
        };
        ArgvOutcome::Exited {
            code: status.code(),
            output: CapturedOutput {
                stdout,
                stdout_truncated,
            },
            stderr_empty,
            detail,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn find_system_tool(name: &str, extra_dirs: &[&str]) -> Option<PathBuf> {
    crate::shell::search_path(name).or_else(|| {
        extra_dirs
            .iter()
            .map(|dir| Path::new(dir).join(name))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(windows)]
fn windows_system32_tool(exe: &str) -> Option<PathBuf> {
    if let Some(found) = crate::shell::search_path(exe) {
        return Some(found);
    }
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let candidate = root.join("System32").join(exe);
    candidate.is_file().then_some(candidate)
}

/// Probes listening TCP/UDP ports on this machine using direct-argv read-only OS tools
/// (`netstat.exe` on Windows, `lsof` on macOS, `ss`/`netstat`/`lsof` on Linux) (R9).
///
/// Missing tools or restricted permissions return [`MonitorModuleStatus::Unavailable`]
/// rather than failing the monitor.
pub async fn probe_local_ports(timeout: Duration) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    #[cfg(windows)]
    {
        let Some(program) = windows_system32_tool("netstat.exe") else {
            return MonitorModuleStatus::unavailable(
                "netstat.exe was not found on this Windows machine",
            );
        };
        probe_ports_with_argv(
            &program,
            &["-ano"],
            &[],
            timeout,
            parse_windows_netstat_ports,
        )
        .await
    }

    #[cfg(target_os = "macos")]
    {
        let Some(program) = find_system_tool("lsof", &["/usr/sbin", "/usr/bin"]) else {
            return MonitorModuleStatus::unavailable("lsof was not found on this macOS machine");
        };
        probe_ports_with_argv_inner(
            &program,
            &["-nP", "-iTCP", "-sTCP:LISTEN", "-iUDP"],
            &[("LC_ALL", "C")],
            timeout,
            parse_lsof_ports,
            true,
        )
        .await
    }

    #[cfg(target_os = "linux")]
    {
        const UNIX_DIRS: &[&str] = &["/usr/sbin", "/sbin", "/usr/bin", "/bin"];
        if let Some(ss) = find_system_tool("ss", UNIX_DIRS) {
            let primary = probe_ports_with_argv(
                &ss,
                &["-tulnp"],
                &[("LC_ALL", "C")],
                timeout,
                parse_ss_ports,
            )
            .await;
            if primary.is_available() {
                return primary;
            }
            return probe_ports_with_argv(
                &ss,
                &["-tuln"],
                &[("LC_ALL", "C")],
                timeout,
                parse_ss_ports,
            )
            .await;
        }
        if let Some(netstat) = find_system_tool("netstat", UNIX_DIRS) {
            let primary = probe_ports_with_argv(
                &netstat,
                &["-tulnp"],
                &[("LC_ALL", "C")],
                timeout,
                parse_netstat_ports,
            )
            .await;
            if primary.is_available() {
                return primary;
            }
            return probe_ports_with_argv(
                &netstat,
                &["-tuln"],
                &[("LC_ALL", "C")],
                timeout,
                parse_netstat_ports,
            )
            .await;
        }
        if let Some(lsof) = find_system_tool("lsof", UNIX_DIRS) {
            return probe_ports_with_argv_inner(
                &lsof,
                &["-nP", "-iTCP", "-sTCP:LISTEN", "-iUDP"],
                &[("LC_ALL", "C")],
                timeout,
                parse_lsof_ports,
                true,
            )
            .await;
        }
        MonitorModuleStatus::unavailable(
            "neither ss, netstat, nor lsof is installed on this machine",
        )
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = timeout;
        MonitorModuleStatus::unavailable(
            "local listening-port probing is unavailable on this operating system",
        )
    }
}

#[cfg(not(target_os = "macos"))]
async fn probe_ports_with_argv(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    parser: fn(&str) -> Vec<NetworkPortEntry>,
) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    probe_ports_with_argv_inner(program, args, envs, timeout, parser, false).await
}

fn interpret_ports_outcome(
    program: &Path,
    timeout: Duration,
    outcome: ArgvOutcome,
    parser: fn(&str) -> Vec<NetworkPortEntry>,
    allow_lsof_partial_exit_1: bool,
) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    match outcome {
        ArgvOutcome::Success(mut output) => {
            trim_truncated_line(&mut output);
            let text = decode_os_stdout(&output.stdout);
            MonitorModuleStatus::Available(parser(&text))
        }
        ArgvOutcome::Exited {
            code: Some(1),
            mut output,
            stderr_empty,
            detail,
        } if allow_lsof_partial_exit_1 => {
            // `lsof` exits with status 1 when any `-i` filter matches zero sockets
            // (for example, an unprivileged macOS user with UDP sockets but zero
            // TCP LISTEN sockets, or zero matching sockets altogether) even though
            // stdout contains a valid `COMMAND ...` table or clean empty result.
            trim_truncated_line(&mut output);
            let text = decode_os_stdout(&output.stdout);
            let valid_table = text
                .lines()
                .next()
                .is_some_and(|line| line.trim_start().starts_with("COMMAND"));
            if valid_table || (stderr_empty && text.trim().is_empty()) {
                MonitorModuleStatus::Available(parser(&text))
            } else {
                MonitorModuleStatus::error(format!("{} failed: {detail}", program.display()))
            }
        }
        ArgvOutcome::NotFound => MonitorModuleStatus::unavailable(format!(
            "{} is not installed on this machine",
            program.display()
        )),
        ArgvOutcome::PermissionDenied(reason) => MonitorModuleStatus::unavailable(format!(
            "permission denied running {}: {reason}",
            program.display()
        )),
        ArgvOutcome::TimedOut => MonitorModuleStatus::error(format!(
            "{} timed out after {} ms",
            program.display(),
            timeout.as_millis()
        )),
        ArgvOutcome::Exited { detail, .. } | ArgvOutcome::Failed(detail) => {
            MonitorModuleStatus::error(format!("{} failed: {detail}", program.display()))
        }
    }
}

async fn probe_ports_with_argv_inner(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    parser: fn(&str) -> Vec<NetworkPortEntry>,
    allow_lsof_partial_exit_1: bool,
) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    let outcome = run_readonly_argv(program, args, envs, timeout, DEFAULT_PORTS_MAX_BYTES).await;
    interpret_ports_outcome(program, timeout, outcome, parser, allow_lsof_partial_exit_1)
}

/// Probes local system services using direct-argv read-only OS tools (`sc.exe` on Windows,
/// `launchctl` on macOS, `systemctl` on Linux) (R9).
///
/// Missing service managers or restricted permissions return
/// [`MonitorModuleStatus::Unavailable`] rather than failing the monitor.
pub async fn probe_local_services(timeout: Duration) -> MonitorModuleStatus<SystemServiceOverview> {
    #[cfg(windows)]
    {
        let Some(program) = windows_system32_tool("sc.exe") else {
            return MonitorModuleStatus::unavailable(
                "sc.exe was not found on this Windows machine",
            );
        };
        probe_services_with_argv(
            &program,
            &["query", "state=", "all"],
            &[],
            timeout,
            ServiceManagerKind::WindowsScm,
            parse_windows_sc_query,
        )
        .await
    }

    #[cfg(target_os = "macos")]
    {
        let Some(program) = find_system_tool("launchctl", &["/bin", "/usr/bin"]) else {
            return MonitorModuleStatus::unavailable(
                "launchctl was not found on this macOS machine",
            );
        };
        probe_services_with_argv(
            &program,
            &["list"],
            &[("LC_ALL", "C")],
            timeout,
            ServiceManagerKind::Launchd,
            parse_launchctl_list,
        )
        .await
    }

    #[cfg(target_os = "linux")]
    {
        if !Path::new("/run/systemd/system").is_dir() {
            return MonitorModuleStatus::unavailable(
                "systemd is not running as PID 1 on this machine",
            );
        }
        let Some(program) = find_system_tool("systemctl", &["/usr/bin", "/bin"]) else {
            return MonitorModuleStatus::unavailable(
                "systemctl was not found on this Linux machine",
            );
        };
        probe_services_with_argv(
            &program,
            &[
                "list-units",
                "--type=service",
                "--all",
                "--no-pager",
                "--no-legend",
                "--plain",
            ],
            &[("LC_ALL", "C")],
            timeout,
            ServiceManagerKind::Systemd,
            parse_systemd_units,
        )
        .await
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = timeout;
        MonitorModuleStatus::unavailable(
            "local system service probing is unavailable on this operating system",
        )
    }
}

/// Executes a confirmed local system service lifecycle action (`Start`/`Stop`/`Restart`/`Reload`)
/// using direct-argv OS tools (never a shell, never `sudo`) (R8).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] for invalid service names, [`MonitorError::Unsupported`]
/// when the manager/tool/action is unavailable on this machine, or [`MonitorError::CommandFailed`]
/// with permission diagnostics on failure.
pub async fn run_local_service_action(
    manager: ServiceManagerKind,
    unit: &str,
    action: ServiceAction,
    timeout: Duration,
) -> Result<(), MonitorError> {
    let steps = service_action_args(manager, unit, action)?;
    let (program, envs): (PathBuf, &[(&str, &str)]) = match manager {
        #[cfg(target_os = "linux")]
        ServiceManagerKind::Systemd => {
            if !Path::new("/run/systemd/system").is_dir() {
                return Err(MonitorError::Unsupported(
                    "systemd is not running as PID 1 on this machine".to_owned(),
                ));
            }
            let Some(program) = find_system_tool("systemctl", &["/usr/bin", "/bin"]) else {
                return Err(MonitorError::Unsupported(
                    "systemctl was not found on this Linux machine".to_owned(),
                ));
            };
            (program, &[("LC_ALL", "C")])
        }
        #[cfg(target_os = "macos")]
        ServiceManagerKind::Launchd => {
            let Some(program) = find_system_tool("launchctl", &["/bin", "/usr/bin"]) else {
                return Err(MonitorError::Unsupported(
                    "launchctl was not found on this macOS machine".to_owned(),
                ));
            };
            (program, &[("LC_ALL", "C")])
        }
        #[cfg(windows)]
        ServiceManagerKind::WindowsScm => {
            let Some(program) = windows_system32_tool("sc.exe") else {
                return Err(MonitorError::Unsupported(
                    "sc.exe was not found on this Windows machine".to_owned(),
                ));
            };
            (program, &[])
        }
        #[allow(unreachable_patterns)]
        _ => {
            return Err(MonitorError::Unsupported(format!(
                "{} is not available on this operating system",
                manager.label()
            )));
        }
    };
    run_local_service_action_with_program(&program, manager, unit, action, &steps, envs, timeout)
        .await
}

async fn run_local_service_action_with_program(
    program: &Path,
    manager: ServiceManagerKind,
    unit: &str,
    action: ServiceAction,
    steps: &[Vec<String>],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Result<(), MonitorError> {
    for step in steps {
        let arg_refs: Vec<&str> = step.iter().map(String::as_str).collect();
        match run_readonly_argv(program, &arg_refs, envs, timeout, DEFAULT_ACTION_MAX_BYTES).await {
            ArgvOutcome::Success(_) => {}
            ArgvOutcome::NotFound => {
                return Err(MonitorError::Unsupported(format!(
                    "{} is not installed on this machine",
                    program.display()
                )));
            }
            ArgvOutcome::PermissionDenied(reason) => {
                return Err(classify_service_action_error(
                    manager,
                    action,
                    unit,
                    ServicePrivilege::CurrentUser,
                    &reason,
                    "",
                ));
            }
            ArgvOutcome::TimedOut => {
                return Err(MonitorError::Exec(
                    shellune_core::monitor::ExecError::Timeout(timeout),
                ));
            }
            ArgvOutcome::Exited { detail, output, .. } => {
                let stdout = decode_os_stdout(&output.stdout);
                return Err(classify_service_action_error(
                    manager,
                    action,
                    unit,
                    ServicePrivilege::CurrentUser,
                    &detail,
                    &stdout,
                ));
            }
            ArgvOutcome::Failed(detail) => {
                return Err(classify_service_action_error(
                    manager,
                    action,
                    unit,
                    ServicePrivilege::CurrentUser,
                    &detail,
                    "",
                ));
            }
        }
    }
    Ok(())
}

async fn probe_services_with_argv(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    manager: ServiceManagerKind,
    parser: fn(&str) -> Vec<shellune_core::monitor::SystemServiceEntry>,
) -> MonitorModuleStatus<SystemServiceOverview> {
    match run_readonly_argv(program, args, envs, timeout, DEFAULT_SERVICES_MAX_BYTES).await {
        ArgvOutcome::Success(mut output) => {
            trim_truncated_line(&mut output);
            let text = decode_os_stdout(&output.stdout);
            MonitorModuleStatus::Available(SystemServiceOverview {
                manager,
                services: parser(&text),
            })
        }
        ArgvOutcome::NotFound => MonitorModuleStatus::unavailable(format!(
            "{} is not installed on this machine",
            program.display()
        )),
        ArgvOutcome::PermissionDenied(reason) => MonitorModuleStatus::unavailable(format!(
            "permission denied querying {}: {reason}",
            manager.label()
        )),
        ArgvOutcome::TimedOut => MonitorModuleStatus::error(format!(
            "{} timed out after {} ms",
            program.display(),
            timeout.as_millis()
        )),
        ArgvOutcome::Exited { detail, .. } | ArgvOutcome::Failed(detail) => {
            MonitorModuleStatus::error(format!("{} failed: {detail}", program.display()))
        }
    }
}

struct CapturedOutput {
    stdout: Vec<u8>,
    stdout_truncated: bool,
}

/// Decodes stdout/stderr from local OS utilities (`sc.exe`, `netstat.exe`, etc.).
///
/// Prefers strict UTF-8 (zero copy). On Windows, falls back to the system OEM/ANSI
/// code page (`CP_OEMCP`, then `CP_ACP`) via `MultiByteToWideChar` so localized Windows
/// service display names (such as Chinese GBK output from `sc.exe`) render cleanly
/// instead of showing replacement mojibake.
fn decode_os_stdout(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return std::borrow::Cow::Borrowed(text);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{
            CP_ACP, CP_OEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar,
        };
        if let Ok(len) = i32::try_from(bytes.len())
            && len > 0
        {
            for (code_page, flags) in [
                (CP_OEMCP, MB_ERR_INVALID_CHARS),
                (CP_ACP, MB_ERR_INVALID_CHARS),
                (CP_OEMCP, 0),
                (CP_ACP, 0),
            ] {
                // SAFETY: `bytes.as_ptr()` is valid for `len` bytes; passing null/0 queries
                // the required UTF-16 output length without writing memory.
                let needed = unsafe {
                    MultiByteToWideChar(
                        code_page,
                        flags,
                        bytes.as_ptr(),
                        len,
                        std::ptr::null_mut(),
                        0,
                    )
                };
                if needed > 0 {
                    let mut wide = vec![0u16; needed as usize];
                    // SAFETY: `wide` has exact capacity `needed` UTF-16 code units.
                    let written = unsafe {
                        MultiByteToWideChar(
                            code_page,
                            flags,
                            bytes.as_ptr(),
                            len,
                            wide.as_mut_ptr(),
                            needed,
                        )
                    };
                    if written > 0 {
                        wide.truncate(written as usize);
                        return std::borrow::Cow::Owned(String::from_utf16_lossy(&wide));
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(bytes)
}

/// Drops any incomplete trailing line when stdout hit the capture byte cap.
fn trim_truncated_line(output: &mut CapturedOutput) {
    if output.stdout_truncated {
        let keep = output
            .stdout
            .iter()
            .rposition(|byte| *byte == b'\n')
            .unwrap_or(0);
        output.stdout.truncate(keep);
    }
}

/// Reads up to `max_bytes`, then keeps draining (discarding) so the child never
/// blocks on a full pipe; the caller's timeout bounds the whole read.
async fn read_capped<R: AsyncRead + Unpin>(reader: Option<R>, max_bytes: usize) -> (Vec<u8>, bool) {
    let Some(mut reader) = reader else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = max_bytes.saturating_sub(kept.len());
                if read > room {
                    truncated = true;
                }
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        }
    }
    (kept, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::monitor::ProcessSignal;

    #[test]
    fn shellune_itself_and_system_processes_are_sensitive() {
        assert!(LocalMonitor::is_sensitive_process(std::process::id(), "x"));
        assert!(LocalMonitor::is_sensitive_process(1, "anything"));
        assert!(LocalMonitor::is_sensitive_process(4242, "launchd"));
        assert!(LocalMonitor::is_sensitive_process(4242, "CSRSS.EXE"));
        assert!(!LocalMonitor::is_sensitive_process(4242, "sleep"));
    }

    #[cfg(unix)]
    #[test]
    fn signals_reach_only_a_child_this_test_started() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("sleep starts");
        let pid = child.id();
        let monitor = LocalMonitor::new();
        monitor
            .send_process_action(pid, ProcessAction::Signal(ProcessSignal::Stop))
            .expect("STOP");
        monitor
            .send_process_action(pid, ProcessAction::Signal(ProcessSignal::Cont))
            .expect("CONT");
        monitor
            .send_process_action(pid, ProcessAction::Signal(ProcessSignal::Term))
            .expect("TERM");
        let status = child.wait().expect("child exits");
        assert_eq!(status.signal(), Some(libc::SIGTERM));

        // The process is gone and reaped: a further signal is a reported failure.
        assert!(matches!(
            monitor.send_process_action(pid, ProcessAction::Signal(ProcessSignal::Kill)),
            Err(MonitorError::CommandFailed { .. })
        ));
    }

    #[test]
    fn container_terminal_commands_are_argv_without_a_shell_or_sudo() {
        let cli =
            LocalContainerCli::with_program(ContainerEngine::Podman, "/opt/podman/bin/podman");
        let logs = cli.logs_command("web-1", 200, true).expect("logs");
        assert_eq!(logs.program, PathBuf::from("/opt/podman/bin/podman"));
        assert_eq!(logs.args, ["logs", "--tail", "200", "-f", "web-1"]);
        let shell = cli.shell_command("web-1", None).expect("shell");
        assert_eq!(shell.args[..3], ["exec", "-it", "web-1"]);
        assert_eq!(shell.argv().len(), 1 + shell.args.len());
        let builder = shell.to_command_builder();
        assert_eq!(builder.get_argv().len(), 1 + shell.args.len());
        assert!(!shell.args.iter().any(|arg| arg == "sudo"));
        assert!(matches!(
            cli.logs_command("web; rm -rf /", 10, false),
            Err(MonitorError::InvalidArgument(_))
        ));
        assert!(matches!(
            cli.shell_command("web", Some("bash -i")),
            Err(MonitorError::InvalidArgument(_))
        ));
    }
}
