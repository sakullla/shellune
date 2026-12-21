//! Transport-agnostic resource, process, and container (Docker/Podman) monitoring
//! domain types, parsers, and command builders (R1, R2).
//!
//! Nothing here opens a connection or spawns a process: the SSH layer runs the probe
//! commands over a non-interactive `exec` channel, and the local terminal layer samples
//! this machine directly, and both translate into these types. Missing or restricted
//! metrics degrade to `None` gaps (never fabricated zeroes) or explicit [`MonitorError`]
//! variants so the UI can explain the reason and stop polling.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Failure of one bounded non-interactive command execution (for example an SSH
/// `exec_bounded` call or a local container CLI invocation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// The underlying SSH transport was closed or dropped before completion.
    ConnectionLost(String),
    /// The server refused to open or execute the command channel.
    Unavailable(String),
    /// The command exceeded its timeout budget.
    Timeout(Duration),
    /// The caller cancelled the command before completion.
    Cancelled,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectionLost(reason) => write!(formatter, "SSH connection lost: {reason}"),
            Self::Unavailable(reason) => write!(formatter, "remote exec unavailable: {reason}"),
            Self::Timeout(duration) => write!(
                formatter,
                "remote command timed out after {} ms",
                duration.as_millis()
            ),
            Self::Cancelled => write!(formatter, "remote command cancelled"),
        }
    }
}

impl std::error::Error for ExecError {}

/// Default timeout for one remote monitor probe or control command.
pub const DEFAULT_MONITOR_TIMEOUT: Duration = Duration::from_secs(6);

/// Maximum output bytes captured by a resource probe (256 KiB).
pub const DEFAULT_RESOURCE_MAX_BYTES: usize = 256 * 1024;

/// Maximum output bytes captured by a process list probe (1 MiB).
pub const DEFAULT_PROCESS_MAX_BYTES: usize = 1024 * 1024;

/// Maximum output bytes captured by a container overview probe (1 MiB).
pub const DEFAULT_CONTAINER_MAX_BYTES: usize = 1024 * 1024;

/// Maximum output bytes captured by a signal or container action command (64 KiB).
pub const DEFAULT_ACTION_MAX_BYTES: usize = 64 * 1024;

/// Default ring-buffer depth for [`ResourceSampler`] trend history.
pub const DEFAULT_HISTORY_CAPACITY: usize = 60;

/// Single-shot read-only POSIX/Linux resource probe.
///
/// Uses explicit section markers so partial unavailability (for example on Dropbear,
/// BusyBox, minimal containers, or BSD hosts) never corrupts the sections that succeeded.
pub const RESOURCE_PROBE_COMMAND: &str = concat!(
    "printf -- '---SL:HOST---\\n'; ",
    "(hostname 2>/dev/null || uname -n 2>/dev/null) || true; ",
    "printf -- '---SL:UNAME---\\n'; ",
    "(uname -srm 2>/dev/null || uname -a 2>/dev/null) || true; ",
    "printf -- '---SL:OS---\\n'; ",
    "cat /etc/os-release 2>/dev/null || true; ",
    "printf -- '---SL:UPTIME---\\n'; ",
    "cat /proc/uptime 2>/dev/null || true; ",
    "printf -- '---SL:LOADAVG---\\n'; ",
    "cat /proc/loadavg 2>/dev/null || true; ",
    "printf -- '---SL:CPUS---\\n'; ",
    "(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || grep -c '^processor' /proc/cpuinfo 2>/dev/null) || true; ",
    "printf -- '---SL:STAT---\\n'; ",
    "(head -n 1 /proc/stat 2>/dev/null || sed -n '1p' /proc/stat 2>/dev/null) || true; ",
    "printf -- '---SL:MEMINFO---\\n'; ",
    "cat /proc/meminfo 2>/dev/null || true; ",
    "printf -- '---SL:NETDEV---\\n'; ",
    "cat /proc/net/dev 2>/dev/null || true; ",
    "printf -- '---SL:DF---\\n'; ",
    "(df -Pk 2>/dev/null || df -k 2>/dev/null) || true; ",
    "printf -- '---SL:END---\\n'"
);

/// Single-shot read-only POSIX/Linux process list probe.
///
/// Detects GNU `ps` (`user:32=`), BSD/macOS `ps`, and BusyBox compact `ps` using `$$`
/// (the probe shell's own PID, always visible even under `hidepid=2`) before streaming
/// the full process table directly to stdout.
pub const PROCESS_PROBE_COMMAND: &str = concat!(
    "if LC_ALL=C ps -p $$ -o pid=,ppid=,user:32=,stat=,pcpu=,pmem=,rss=,etime=,args= >/dev/null 2>&1; then ",
    "printf -- '---SL:PS-FULL---\\n'; ",
    "LC_ALL=C ps -eo pid=,ppid=,user:32=,stat=,pcpu=,pmem=,rss=,etime=,args= 2>/dev/null; ",
    "elif LC_ALL=C ps -p $$ -o pid=,ppid=,user=,stat=,pcpu=,pmem=,rss=,etime=,args= >/dev/null 2>&1; then ",
    "printf -- '---SL:PS-FULL---\\n'; ",
    "LC_ALL=C ps -eo pid=,ppid=,user=,stat=,pcpu=,pmem=,rss=,etime=,args= 2>/dev/null; ",
    "elif ps -o pid,ppid,user,stat,rss,args >/dev/null 2>&1; then ",
    "printf -- '---SL:PS-COMPACT---\\n'; ",
    "ps -o pid,ppid,user,stat,rss,args 2>/dev/null; ",
    "else printf -- '---SL:PS-UNSUPPORTED---\\n'; fi"
);

/// Why a monitor probe, parse, or control command failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorError {
    /// Underlying SSH `exec_bounded` transport failure, timeout, or cancellation.
    Exec(ExecError),
    /// The remote host does not expose compatible Linux/POSIX monitoring commands or files.
    Unsupported(String),
    /// Neither Docker nor Podman (or the specifically requested engine) was found on the host.
    EngineNotFound {
        /// Which engine preference was requested.
        preference: ContainerEnginePreference,
    },
    /// The current privilege mode lacks permission to talk to the container engine.
    PermissionDenied {
        /// Detected container engine.
        engine: ContainerEngine,
        /// Explicit privilege mode that was attempted (never silently escalated).
        privilege: ContainerPrivilege,
        /// Sanitized remote diagnostic detail.
        detail: String,
    },
    /// The container CLI exists, but its daemon/socket is unreachable or stopped.
    DaemonUnavailable {
        /// Detected container engine.
        engine: ContainerEngine,
        /// Sanitized remote diagnostic detail.
        detail: String,
    },
    /// A remote command returned a non-zero exit status or malformed output.
    CommandFailed {
        /// Sanitized remote diagnostic detail.
        detail: String,
    },
    /// Caller passed an invalid PID, container identifier, or shell argument.
    InvalidArgument(String),
}

impl From<ExecError> for MonitorError {
    fn from(error: ExecError) -> Self {
        Self::Exec(error)
    }
}

impl std::fmt::Display for MonitorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exec(error) => write!(formatter, "{error}"),
            Self::Unsupported(reason) => write!(formatter, "monitoring unsupported: {reason}"),
            Self::EngineNotFound { preference } => match preference {
                ContainerEnginePreference::Auto => {
                    write!(formatter, "neither docker nor podman was found on the host")
                }
                ContainerEnginePreference::Docker => {
                    write!(formatter, "docker was not found on the host")
                }
                ContainerEnginePreference::Podman => {
                    write!(formatter, "podman was not found on the host")
                }
            },
            Self::PermissionDenied {
                engine,
                privilege,
                detail,
            } => write!(
                formatter,
                "{} permission denied ({}): {detail}",
                engine.cli_name(),
                privilege.label()
            ),
            Self::DaemonUnavailable { engine, detail } => {
                write!(
                    formatter,
                    "{} daemon unavailable: {detail}",
                    engine.cli_name()
                )
            }
            Self::CommandFailed { detail } => write!(formatter, "remote command failed: {detail}"),
            Self::InvalidArgument(reason) => write!(formatter, "invalid argument: {reason}"),
        }
    }
}

impl std::error::Error for MonitorError {}

// ---------------------------------------------------------------------------
// Resource Monitoring (R1)
// ---------------------------------------------------------------------------

/// Basic remote host identity and uptime summary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostSystemInfo {
    /// Remote hostname.
    pub hostname: Option<String>,
    /// Distribution display name (e.g. `Ubuntu 24.04.1 LTS`).
    pub os_name: Option<String>,
    /// Kernel name and release (e.g. `Linux 6.8.0`).
    pub kernel: Option<String>,
    /// CPU architecture (e.g. `x86_64`, `aarch64`).
    pub arch: Option<String>,
    /// System uptime in seconds, when `/proc/uptime` is available.
    pub uptime_secs: Option<u64>,
    /// 1-, 5-, and 15-minute load averages, when `/proc/loadavg` is available.
    pub load_avg: Option<[f32; 3]>,
    /// Logical CPU core count, when available.
    pub cpu_cores: Option<u32>,
}

impl HostSystemInfo {
    fn is_empty(&self) -> bool {
        self.hostname.is_none()
            && self.os_name.is_none()
            && self.kernel.is_none()
            && self.arch.is_none()
            && self.uptime_secs.is_none()
            && self.load_avg.is_none()
            && self.cpu_cores.is_none()
    }
}

/// Cumulative CPU jiffy counters from the aggregate `cpu` line of `/proc/stat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCounter {
    /// Total CPU jiffies across active and idle states.
    pub total: u64,
    /// Idle + iowait jiffies.
    pub idle: u64,
    /// User + nice jiffies, when available.
    pub user: u64,
    /// System + irq + softirq + steal jiffies, when available.
    pub system: u64,
    /// I/O wait jiffies, when available.
    pub iowait: u64,
}

impl CpuCounter {
    /// Constructs a counter with only aggregate total and idle jiffies.
    #[must_use]
    pub const fn new(total: u64, idle: u64) -> Self {
        Self {
            total,
            idle,
            user: 0,
            system: 0,
            iowait: 0,
        }
    }
}

/// Per-category CPU utilization breakdown computed from `/proc/stat` deltas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CpuBreakdown {
    /// User-space (user + nice) CPU percentage (`0.0..=100.0`).
    pub user_percent: f32,
    /// Kernel-space (system + irq + softirq + steal) CPU percentage (`0.0..=100.0`).
    pub system_percent: f32,
    /// I/O wait CPU percentage (`0.0..=100.0`).
    pub iowait_percent: f32,
}

/// Memory utilization snapshot computed from `/proc/meminfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryUsage {
    /// Total physical memory in bytes.
    pub total_bytes: u64,
    /// Used memory in bytes (`total - available`).
    pub used_bytes: u64,
    /// Available memory in bytes.
    pub available_bytes: u64,
    /// Reclaimable page cache and buffers in bytes (`Buffers + Cached + SReclaimable`), if reported.
    pub cached_bytes: Option<u64>,
    /// Used memory percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// Swap utilization snapshot computed from `/proc/meminfo`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwapUsage {
    /// Total swap space in bytes.
    pub total_bytes: u64,
    /// Used swap space in bytes.
    pub used_bytes: u64,
    /// Used swap percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// One mounted filesystem's capacity snapshot from `df -Pk` / `df -k`.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskMountUsage {
    /// Filesystem source (device or mount source).
    pub filesystem: String,
    /// Mount point path (e.g. `/`, `/var`).
    pub mount_point: String,
    /// Total size in bytes.
    pub total_bytes: u64,
    /// Used size in bytes.
    pub used_bytes: u64,
    /// Available size in bytes.
    pub available_bytes: u64,
    /// Utilization percentage (`0.0..=100.0`).
    pub usage_percent: f32,
}

/// Cumulative byte counters for one network interface from `/proc/net/dev`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetInterfaceCounter {
    /// Interface name (e.g. `eth0`, `ens3`, `lo`).
    pub name: String,
    /// Cumulative received bytes.
    pub rx_bytes: u64,
    /// Cumulative transmitted bytes.
    pub tx_bytes: u64,
}

/// Network interface totals plus instantaneous delta rates between consecutive samples.
#[derive(Clone, Debug, PartialEq)]
pub struct NetInterfaceRate {
    /// Interface name.
    pub name: String,
    /// Cumulative received bytes.
    pub rx_bytes_total: u64,
    /// Cumulative transmitted bytes.
    pub tx_bytes_total: u64,
    /// Receive throughput in bytes/sec (`None` on first sample or counter reset).
    pub rx_bytes_per_sec: Option<f64>,
    /// Transmit throughput in bytes/sec (`None` on first sample or counter reset).
    pub tx_bytes_per_sec: Option<f64>,
}

/// Raw parsed resource probe before delta computation against a previous sample.
#[derive(Clone, Debug, PartialEq)]
pub struct RawResourceSample {
    /// Client capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// Host identity and load/uptime metadata.
    pub host: HostSystemInfo,
    /// Aggregate CPU jiffy counter from `/proc/stat`, if present.
    pub cpu: Option<CpuCounter>,
    /// Memory utilization from `/proc/meminfo`, if present.
    pub memory: Option<MemoryUsage>,
    /// Swap utilization from `/proc/meminfo`, if swap is configured.
    pub swap: Option<SwapUsage>,
    /// Disk mount usage entries from `df`.
    pub disks: Vec<DiskMountUsage>,
    /// Raw network interface counters from `/proc/net/dev`.
    pub net: Vec<NetInterfaceCounter>,
}

/// Computed resource snapshot ready for overview cards and trend charts.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceSnapshot {
    /// Client capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// Host identity and load/uptime metadata.
    pub host: HostSystemInfo,
    /// Aggregate CPU percentage (`0.0..=100.0`); `None` on first sample or missing `/proc/stat`.
    pub cpu_percent: Option<f32>,
    /// User / system / I/O wait CPU breakdown when `/proc/stat` deltas are available.
    pub cpu_breakdown: Option<CpuBreakdown>,
    /// Memory utilization, if available.
    pub memory: Option<MemoryUsage>,
    /// Swap utilization, if available and non-zero.
    pub swap: Option<SwapUsage>,
    /// Disk mount usages.
    pub disks: Vec<DiskMountUsage>,
    /// Per-interface network rates.
    pub net: Vec<NetInterfaceRate>,
}

/// One time-series point stored in [`ResourceSampler`].
///
/// Missing metrics are explicitly stored as `None` so trend charts render a gap instead
/// of fabricating a zero value.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceTrendPoint {
    /// Client capture timestamp in Unix milliseconds.
    pub captured_at_ms: u64,
    /// CPU usage percent (`None` = gap).
    pub cpu_percent: Option<f32>,
    /// Memory usage percent (`None` = gap).
    pub memory_percent: Option<f32>,
    /// Swap usage percent (`None` = gap).
    pub swap_percent: Option<f32>,
    /// Disk usage percentages keyed by mount point.
    pub disk_percents: Vec<(String, f32)>,
    /// Network rates `(interface_name, rx_bytes_per_sec, tx_bytes_per_sec)`.
    pub net_rates: Vec<(String, Option<f64>, Option<f64>)>,
}

/// Stateful resource sampler computing CPU/network deltas and retaining bounded trend history.
#[derive(Clone, Debug)]
pub struct ResourceSampler {
    previous: Option<RawResourceSample>,
    history: VecDeque<ResourceTrendPoint>,
    capacity: usize,
}

impl Default for ResourceSampler {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_CAPACITY)
    }
}

impl ResourceSampler {
    /// Creates a new sampler retaining up to `capacity` trend points (minimum 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            previous: None,
            history: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Incorporates a new raw sample, updates deltas against the previous sample, pushes a
    /// trend point, and returns the computed [`ResourceSnapshot`].
    pub fn record_sample(&mut self, sample: RawResourceSample) -> ResourceSnapshot {
        let snapshot = compute_resource_snapshot(self.previous.as_ref(), &sample);
        self.push_point(trend_point(&snapshot));
        self.previous = Some(sample);
        snapshot
    }

    /// Records a [`ResourceSnapshot`] whose deltas were already computed by its source
    /// (for example the local machine collector) and pushes its trend point.
    ///
    /// The raw delta baseline is cleared because the snapshot carries no raw counters;
    /// a later [`Self::record_sample`] therefore starts a fresh baseline instead of
    /// averaging across two different sources. Missing metrics stay `None` gaps, exactly
    /// as with [`Self::record_sample`] and [`Self::record_gap`].
    pub fn record_snapshot(&mut self, snapshot: &ResourceSnapshot) {
        self.previous = None;
        self.push_point(trend_point(snapshot));
    }

    /// Records a missing-sample gap in the trend history and clears the delta baseline so
    /// the next recovered sample does not compute an artificial average across the outage.
    pub fn record_gap(&mut self, captured_at_ms: u64) {
        self.previous = None;
        self.push_point(ResourceTrendPoint {
            captured_at_ms,
            cpu_percent: None,
            memory_percent: None,
            swap_percent: None,
            disk_percents: Vec::new(),
            net_rates: Vec::new(),
        });
    }

    /// Recorded trend points ordered oldest to newest.
    #[must_use]
    pub fn history(&self) -> &VecDeque<ResourceTrendPoint> {
        &self.history
    }

    /// Clears both delta baseline and trend history.
    pub fn reset(&mut self) {
        self.previous = None;
        self.history.clear();
    }

    fn push_point(&mut self, point: ResourceTrendPoint) {
        while self.history.len() >= self.capacity {
            self.history.pop_front();
        }
        self.history.push_back(point);
    }
}

fn trend_point(snapshot: &ResourceSnapshot) -> ResourceTrendPoint {
    ResourceTrendPoint {
        captured_at_ms: snapshot.captured_at_ms,
        cpu_percent: snapshot.cpu_percent,
        memory_percent: snapshot.memory.map(|m| m.usage_percent),
        swap_percent: snapshot.swap.map(|s| s.usage_percent),
        disk_percents: snapshot
            .disks
            .iter()
            .map(|d| (d.mount_point.clone(), d.usage_percent))
            .collect(),
        net_rates: snapshot
            .net
            .iter()
            .map(|n| (n.name.clone(), n.rx_bytes_per_sec, n.tx_bytes_per_sec))
            .collect(),
    }
}

/// Computes a [`ResourceSnapshot`] from `current` and an optional `previous` raw sample.
#[must_use]
pub fn compute_resource_snapshot(
    previous: Option<&RawResourceSample>,
    current: &RawResourceSample,
) -> ResourceSnapshot {
    let (cpu_percent, cpu_breakdown) = match (previous.and_then(|p| p.cpu), current.cpu) {
        (Some(prev), Some(curr)) => (
            compute_cpu_percent(prev, curr),
            compute_cpu_breakdown(prev, curr),
        ),
        _ => (None, None),
    };

    let elapsed_secs = previous.and_then(|prev| {
        let delta_ms = current.captured_at_ms.checked_sub(prev.captured_at_ms)?;
        if delta_ms == 0 {
            None
        } else {
            Some(delta_ms as f64 / 1000.0)
        }
    });

    let prev_net: HashMap<&str, &NetInterfaceCounter> = previous
        .map(|prev| prev.net.iter().map(|n| (n.name.as_str(), n)).collect())
        .unwrap_or_default();

    let net = current
        .net
        .iter()
        .map(|curr| {
            let (rx_bytes_per_sec, tx_bytes_per_sec) =
                match (elapsed_secs, prev_net.get(curr.name.as_str())) {
                    (Some(secs), Some(prev)) => (
                        curr.rx_bytes
                            .checked_sub(prev.rx_bytes)
                            .map(|delta| delta as f64 / secs),
                        curr.tx_bytes
                            .checked_sub(prev.tx_bytes)
                            .map(|delta| delta as f64 / secs),
                    ),
                    _ => (None, None),
                };
            NetInterfaceRate {
                name: curr.name.clone(),
                rx_bytes_total: curr.rx_bytes,
                tx_bytes_total: curr.tx_bytes,
                rx_bytes_per_sec,
                tx_bytes_per_sec,
            }
        })
        .collect();

    ResourceSnapshot {
        captured_at_ms: current.captured_at_ms,
        host: current.host.clone(),
        cpu_percent,
        cpu_breakdown,
        memory: current.memory,
        swap: current.swap,
        disks: current.disks.clone(),
        net,
    }
}

fn compute_cpu_percent(prev: CpuCounter, curr: CpuCounter) -> Option<f32> {
    let total_delta = curr.total.checked_sub(prev.total)?;
    let idle_delta = curr.idle.checked_sub(prev.idle)?;
    if total_delta == 0 {
        return None;
    }
    let active = total_delta.saturating_sub(idle_delta);
    let pct = (active as f64 / total_delta as f64) * 100.0;
    Some(pct.clamp(0.0, 100.0) as f32)
}

fn compute_cpu_breakdown(prev: CpuCounter, curr: CpuCounter) -> Option<CpuBreakdown> {
    let total_delta = curr.total.checked_sub(prev.total)?;
    if total_delta == 0 {
        return None;
    }
    let has_detail =
        curr.user > 0 || curr.system > 0 || curr.iowait > 0 || prev.user > 0 || prev.system > 0;
    if !has_detail {
        return None;
    }
    let user_delta = curr.user.checked_sub(prev.user)?;
    let system_delta = curr.system.checked_sub(prev.system)?;
    let iowait_delta = curr.iowait.checked_sub(prev.iowait)?;
    let to_pct =
        |delta: u64| ((delta as f64 / total_delta as f64) * 100.0).clamp(0.0, 100.0) as f32;
    Some(CpuBreakdown {
        user_percent: to_pct(user_delta),
        system_percent: to_pct(system_delta),
        iowait_percent: to_pct(iowait_delta),
    })
}

/// Parses output produced by [`RESOURCE_PROBE_COMMAND`] into a [`RawResourceSample`].
///
/// Partial probes (for example Dropbear or minimal containers missing `/proc/net/dev` or
/// `/etc/os-release`) succeed with `None` / empty fields for missing metrics. Output with
/// no recognized markers or zero usable metrics returns [`MonitorError::Unsupported`].
///
/// # Errors
///
/// Returns [`MonitorError::Unsupported`] when the output lacks probe markers or contains
/// no usable host/resource metrics.
pub fn parse_resource_sample(
    output: &str,
    captured_at_ms: u64,
) -> Result<RawResourceSample, MonitorError> {
    let sections = split_sections(output);
    if sections.is_empty() {
        return Err(MonitorError::Unsupported(
            "remote host did not return POSIX resource probe markers".to_owned(),
        ));
    }

    let hostname = sections
        .get("HOST")
        .and_then(|s| first_non_empty_line(s))
        .map(str::to_owned);
    let (kernel, arch) = sections
        .get("UNAME")
        .map(|s| parse_uname(s))
        .unwrap_or((None, None));
    let os_name = sections.get("OS").and_then(|s| parse_os_release(s));
    let uptime_secs = sections.get("UPTIME").and_then(|s| parse_proc_uptime(s));
    let load_avg = sections.get("LOADAVG").and_then(|s| parse_proc_loadavg(s));
    let cpu_cores = sections.get("CPUS").and_then(|s| parse_cpu_cores(s));

    let host = HostSystemInfo {
        hostname,
        os_name,
        kernel,
        arch,
        uptime_secs,
        load_avg,
        cpu_cores,
    };

    let cpu = sections.get("STAT").and_then(|s| parse_proc_stat_cpu(s));
    let (memory, swap) = sections
        .get("MEMINFO")
        .map(|s| parse_proc_meminfo(s))
        .unwrap_or((None, None));
    let disks = sections
        .get("DF")
        .map(|s| parse_df_output(s))
        .unwrap_or_default();
    let net = sections
        .get("NETDEV")
        .map(|s| parse_proc_net_dev(s))
        .unwrap_or_default();

    if host.is_empty()
        && cpu.is_none()
        && memory.is_none()
        && swap.is_none()
        && disks.is_empty()
        && net.is_empty()
    {
        return Err(MonitorError::Unsupported(
            "no Linux/POSIX system metrics were available on the remote host".to_owned(),
        ));
    }

    Ok(RawResourceSample {
        captured_at_ms,
        host,
        cpu,
        memory,
        swap,
        disks,
        net,
    })
}

fn split_sections(output: &str) -> HashMap<&str, String> {
    let mut map: HashMap<&str, String> = HashMap::new();
    let mut current: Option<&str> = None;
    for raw_line in output.lines() {
        let trimmed = raw_line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("---SL:")
            && let Some(tag) = rest.strip_suffix("---")
            && !tag.is_empty()
        {
            if tag == "END" {
                current = None;
            } else {
                current = Some(tag);
                map.entry(tag).or_default();
            }
            continue;
        }
        if let Some(tag) = current {
            let entry = map.entry(tag).or_default();
            if !entry.is_empty() {
                entry.push('\n');
            }
            entry.push_str(trimmed);
        }
    }
    map
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

fn parse_uname(text: &str) -> (Option<String>, Option<String>) {
    let Some(line) = first_non_empty_line(text) else {
        return (None, None);
    };
    let parts: Vec<&str> = line.split_whitespace().collect();
    match parts.as_slice() {
        [] => (None, None),
        [sys] => (Some((*sys).to_owned()), None),
        [sys, rel] => (Some(format!("{sys} {rel}")), None),
        [sys, rel, arch] => (Some(format!("{sys} {rel}")), Some((*arch).to_owned())),
        // Fallback when `uname -a` ran: `<sys> <node> <rel> ... <arch> ...`
        [sys, _node, rel, ..] => (Some(format!("{sys} {rel}")), None),
    }
}

fn parse_os_release(text: &str) -> Option<String> {
    let mut pretty: Option<String> = None;
    let mut name: Option<String> = None;
    let mut version: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let value = raw_value.trim().trim_matches(|c| c == '"' || c == '\'');
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "PRETTY_NAME" => pretty = Some(value.to_owned()),
            "NAME" => name = Some(value.to_owned()),
            "VERSION_ID" => version = Some(value.to_owned()),
            _ => {}
        }
    }
    pretty.or_else(|| match (name, version) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n),
        _ => None,
    })
}

fn parse_proc_uptime(text: &str) -> Option<u64> {
    let token = text.split_whitespace().next()?;
    let secs: f64 = token.parse().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some(secs.floor() as u64)
    } else {
        None
    }
}

fn parse_proc_loadavg(text: &str) -> Option<[f32; 3]> {
    let mut iter = text.split_whitespace();
    let one: f32 = iter.next()?.parse().ok()?;
    let five: f32 = iter.next()?.parse().ok()?;
    let fifteen: f32 = iter.next()?.parse().ok()?;
    if [one, five, fifteen]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
    {
        Some([one, five, fifteen])
    } else {
        None
    }
}

fn parse_cpu_cores(text: &str) -> Option<u32> {
    first_non_empty_line(text)?
        .split_whitespace()
        .next()?
        .parse::<u32>()
        .ok()
        .filter(|&count| count > 0)
}

fn parse_proc_stat_cpu(text: &str) -> Option<CpuCounter> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("cpu ") || line.starts_with("cpu\t"))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if fields.len() < 4 {
        return None;
    }
    let user = fields[0];
    let nice = fields[1];
    let system = fields[2];
    let idle = fields[3];
    let iowait = fields.get(4).copied().unwrap_or(0);
    let irq = fields.get(5).copied().unwrap_or(0);
    let softirq = fields.get(6).copied().unwrap_or(0);
    let steal = fields.get(7).copied().unwrap_or(0);

    let idle_all = idle.saturating_add(iowait);
    let user_all = user.saturating_add(nice);
    let system_all = system
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let non_idle = user_all.saturating_add(system_all);
    let total = idle_all.saturating_add(non_idle);
    if total == 0 {
        return None;
    }
    Some(CpuCounter {
        total,
        idle: idle_all,
        user: user_all,
        system: system_all,
        iowait,
    })
}

fn parse_proc_meminfo(text: &str) -> (Option<MemoryUsage>, Option<SwapUsage>) {
    let mut mem_total_kib: Option<u64> = None;
    let mut mem_available_kib: Option<u64> = None;
    let mut mem_free_kib: Option<u64> = None;
    let mut buffers_kib: u64 = 0;
    let mut cached_kib: u64 = 0;
    let mut sreclaimable_kib: u64 = 0;
    let mut swap_total_kib: Option<u64> = None;
    let mut swap_free_kib: Option<u64> = None;

    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(value) = rest
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => mem_total_kib = Some(value),
            "MemAvailable" => mem_available_kib = Some(value),
            "MemFree" => mem_free_kib = Some(value),
            "Buffers" => buffers_kib = value,
            "Cached" => cached_kib = value,
            "SReclaimable" => sreclaimable_kib = value,
            "SwapTotal" => swap_total_kib = Some(value),
            "SwapFree" => swap_free_kib = Some(value),
            _ => {}
        }
    }

    let memory = mem_total_kib.and_then(|total_kib| {
        if total_kib == 0 {
            return None;
        }
        let available_kib = mem_available_kib
            .or_else(|| {
                mem_free_kib.map(|free| free.saturating_add(buffers_kib).saturating_add(cached_kib))
            })
            .unwrap_or(0)
            .min(total_kib);
        let used_kib = total_kib.saturating_sub(available_kib);
        let total_bytes = total_kib.saturating_mul(1024);
        let available_bytes = available_kib.saturating_mul(1024);
        let used_bytes = used_kib.saturating_mul(1024);
        let cache_kib = buffers_kib
            .saturating_add(cached_kib)
            .saturating_add(sreclaimable_kib)
            .min(total_kib);
        let cached_bytes = (cache_kib > 0).then(|| cache_kib.saturating_mul(1024));
        let usage_percent = ((used_kib as f64 / total_kib as f64) * 100.0).clamp(0.0, 100.0) as f32;
        Some(MemoryUsage {
            total_bytes,
            used_bytes,
            available_bytes,
            cached_bytes,
            usage_percent,
        })
    });

    let swap = match (swap_total_kib, swap_free_kib) {
        (Some(total_kib), Some(free_kib)) if total_kib > 0 => {
            let free_kib = free_kib.min(total_kib);
            let used_kib = total_kib.saturating_sub(free_kib);
            let usage_percent =
                ((used_kib as f64 / total_kib as f64) * 100.0).clamp(0.0, 100.0) as f32;
            Some(SwapUsage {
                total_bytes: total_kib.saturating_mul(1024),
                used_bytes: used_kib.saturating_mul(1024),
                usage_percent,
            })
        }
        _ => None,
    };

    (memory, swap)
}

fn parse_proc_net_dev(text: &str) -> Vec<NetInterfaceCounter> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((raw_iface, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = raw_iface.trim();
        if iface.is_empty() || iface.contains('|') {
            continue;
        }
        let nums: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|tok| tok.parse::<u64>().ok())
            .collect();
        // Linux /proc/net/dev has 8 receive columns (rx_bytes at index 0) and
        // 8 transmit columns (tx_bytes at index 8).
        if nums.len() >= 10 {
            out.push(NetInterfaceCounter {
                name: iface.to_owned(),
                rx_bytes: nums[0],
                tx_bytes: nums[8],
            });
        }
    }
    out
}

fn parse_df_output(text: &str) -> Vec<DiskMountUsage> {
    let mut disks = Vec::new();
    let mut seen_mounts = std::collections::HashSet::new();
    let mut pending_filesystem: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("Filesystem") {
            pending_filesystem = None;
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() == 1 {
            // Wrapped BusyBox/older `df -k` line: device name alone on line 1.
            pending_filesystem = Some(tokens[0].to_owned());
            continue;
        }

        let (filesystem, numeric_start, rest_line) = if let Some(fs) = pending_filesystem.take() {
            (fs, 0usize, line)
        } else {
            if tokens.len() < 6 {
                continue;
            }
            (tokens[0].to_owned(), 1usize, line)
        };

        let Some(entry) = parse_df_row(&filesystem, numeric_start, rest_line) else {
            continue;
        };
        if entry.total_bytes == 0 || !seen_mounts.insert(entry.mount_point.clone()) {
            continue;
        }
        disks.push(entry);
    }
    disks
}

fn parse_df_row(filesystem: &str, skip_fields: usize, line: &str) -> Option<DiskMountUsage> {
    // Parse 4 fields after `skip_fields`: total_kib, used_kib, avail_kib, capacity%,
    // then take the remainder of the line as mount_point (preserving spaces in mount paths).
    let mut cursor = line;
    for _ in 0..skip_fields {
        cursor = cursor.trim_start();
        let split = cursor.find(char::is_whitespace)?;
        cursor = &cursor[split..];
    }

    let mut parsed_nums = [0u64; 3];
    for slot in &mut parsed_nums {
        cursor = cursor.trim_start();
        let split = cursor.find(char::is_whitespace)?;
        let token = &cursor[..split];
        *slot = token.parse::<u64>().ok()?;
        cursor = &cursor[split..];
    }

    // Capacity column (e.g. `42%` or `-`).
    cursor = cursor.trim_start();
    let cap_end = cursor.find(char::is_whitespace)?;
    let cap_token = &cursor[..cap_end];
    let mount_point = cursor[cap_end..].trim();
    if mount_point.is_empty() {
        return None;
    }

    let total_bytes = parsed_nums[0].saturating_mul(1024);
    let used_bytes = parsed_nums[1].saturating_mul(1024);
    let available_bytes = parsed_nums[2].saturating_mul(1024);
    let usage_percent = cap_token
        .strip_suffix('%')
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.clamp(0.0, 100.0))
        .unwrap_or_else(|| {
            if parsed_nums[0] == 0 {
                0.0
            } else {
                ((parsed_nums[1] as f64 / parsed_nums[0] as f64) * 100.0).clamp(0.0, 100.0) as f32
            }
        });

    Some(DiskMountUsage {
        filesystem: filesystem.to_owned(),
        mount_point: mount_point.to_owned(),
        total_bytes,
        used_bytes,
        available_bytes,
        usage_percent,
    })
}

// ---------------------------------------------------------------------------
// Process Monitoring & Signal Commands (R2)
// ---------------------------------------------------------------------------

/// One remote process row parsed from `ps`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessEntry {
    /// Process identifier.
    pub pid: u32,
    /// Parent process identifier, if reported.
    pub ppid: Option<u32>,
    /// Effective username or UID.
    pub user: String,
    /// Process state string (e.g. `Ss`, `R+`, `Z`).
    pub state: String,
    /// CPU usage percent, if reported by `ps`.
    pub cpu_percent: Option<f32>,
    /// Memory usage percent, if reported by `ps`.
    pub mem_percent: Option<f32>,
    /// Resident Set Size in KiB, if reported.
    pub rss_kib: Option<u64>,
    /// Elapsed runtime string (e.g. `02:14:33`, `3-01:10:00`), if reported.
    pub elapsed: Option<String>,
    /// Short command name extracted from [`Self::command_line`].
    pub command: String,
    /// Full command line (`args`).
    pub command_line: String,
}

/// POSIX signals supported by the remote process manager (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessSignal {
    /// Graceful termination (`SIGTERM`).
    Term,
    /// Hangup / reload (`SIGHUP`).
    Hup,
    /// Pause execution (`SIGSTOP`).
    Stop,
    /// Resume stopped process (`SIGCONT`).
    Cont,
    /// Forced termination (`SIGKILL`) — destructive, requires explicit user confirmation.
    Kill,
}

impl ProcessSignal {
    /// Standard POSIX signal name without the `SIG` prefix.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Hup => "HUP",
            Self::Stop => "STOP",
            Self::Cont => "CONT",
            Self::Kill => "KILL",
        }
    }

    /// Whether the UI must show a confirmation dialog naming the target PID and command
    /// before dispatching this signal (R2).
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, Self::Kill)
    }
}

/// Process-control family a monitored host supports (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPlatform {
    /// POSIX hosts (Linux, macOS, BSD, and every SSH host): named signals.
    Posix,
    /// Windows: no signals, only terminating a process.
    Windows,
}

impl ProcessPlatform {
    /// The family of the machine this code runs on.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    /// The process actions this platform offers, in display order.
    ///
    /// POSIX offers `TERM`, `HUP`, `STOP`, `CONT`, and `KILL`; Windows offers only
    /// [`ProcessAction::Terminate`], so the UI never shows a signal the platform lacks.
    #[must_use]
    pub const fn process_actions(self) -> &'static [ProcessAction] {
        match self {
            Self::Posix => &POSIX_PROCESS_ACTIONS,
            Self::Windows => &WINDOWS_PROCESS_ACTIONS,
        }
    }

    /// Whether `action` is offered on this platform.
    #[must_use]
    pub fn supports(self, action: ProcessAction) -> bool {
        self.process_actions().contains(&action)
    }

    /// Whether the platform reports a load average (Windows does not).
    #[must_use]
    pub const fn has_load_average(self) -> bool {
        matches!(self, Self::Posix)
    }
}

/// One control action the process manager can apply to a process (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessAction {
    /// Send a POSIX signal.
    Signal(ProcessSignal),
    /// End the process (Windows `TerminateProcess`) — requires explicit confirmation.
    Terminate,
}

impl ProcessAction {
    /// Whether the UI must confirm the target PID and name before dispatching (R2).
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        match self {
            Self::Signal(signal) => signal.requires_confirmation(),
            Self::Terminate => true,
        }
    }
}

/// Actions offered by POSIX hosts, in display order.
pub const POSIX_PROCESS_ACTIONS: [ProcessAction; 5] = [
    ProcessAction::Signal(ProcessSignal::Term),
    ProcessAction::Signal(ProcessSignal::Hup),
    ProcessAction::Signal(ProcessSignal::Stop),
    ProcessAction::Signal(ProcessSignal::Cont),
    ProcessAction::Signal(ProcessSignal::Kill),
];

/// Actions offered by Windows hosts.
pub const WINDOWS_PROCESS_ACTIONS: [ProcessAction; 1] = [ProcessAction::Terminate];

/// Process names whose termination can destabilize or log out the machine.
///
/// Compared case-insensitively against the process name.
pub const SENSITIVE_PROCESS_NAMES: [&str; 10] = [
    "launchd",
    "systemd",
    "init",
    "kernel_task",
    "System",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "smss.exe",
];

/// Whether acting on a process deserves an extra warning (R2).
///
/// Flags the caller's own process (`own_pid`, normally Shellune itself), PID 0 and 1,
/// and the system-critical names in [`SENSITIVE_PROCESS_NAMES`]. This only adds a
/// warning; it never blocks the action.
#[must_use]
pub fn is_sensitive_process(pid: u32, name: &str, own_pid: u32) -> bool {
    pid == 0
        || pid == 1
        || pid == own_pid
        || SENSITIVE_PROCESS_NAMES
            .iter()
            .any(|sensitive| sensitive.eq_ignore_ascii_case(name.trim()))
}

/// Builds a safe POSIX `kill` command for `pid` and `signal`.
///
/// Rejects `pid == 0` so a caller can never accidentally signal the entire process group.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] when `pid == 0`.
pub fn process_signal_command(pid: u32, signal: ProcessSignal) -> Result<String, MonitorError> {
    if pid == 0 {
        return Err(MonitorError::InvalidArgument(
            "PID must be a positive integer".to_owned(),
        ));
    }
    Ok(format!("kill -{} {pid}", signal.name()))
}

/// Parses output produced by [`PROCESS_PROBE_COMMAND`] (or raw `ps -eo ...` lines).
///
/// # Errors
///
/// Returns [`MonitorError::Unsupported`] when the host explicitly reports unsupported `ps`
/// or produces output containing zero parseable process rows.
pub fn parse_processes(output: &str) -> Result<Vec<ProcessEntry>, MonitorError> {
    let mut mode = PsFormat::Full;
    let mut saw_non_empty = false;
    let mut entries = Vec::new();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        match line {
            "---SL:PS-FULL---" => {
                mode = PsFormat::Full;
                continue;
            }
            "---SL:PS-COMPACT---" => {
                mode = PsFormat::Compact;
                continue;
            }
            "---SL:PS-UNSUPPORTED---" => {
                return Err(MonitorError::Unsupported(
                    "remote host does not provide a compatible ps command".to_owned(),
                ));
            }
            _ => {}
        }
        saw_non_empty = true;

        // Skip optional header row (`PID PPID USER ...`).
        if line
            .split_whitespace()
            .next()
            .is_some_and(|first| first.eq_ignore_ascii_case("PID"))
        {
            continue;
        }

        let parsed = match mode {
            PsFormat::Full => parse_ps_full_line(line),
            PsFormat::Compact => parse_ps_compact_line(line),
        };
        if let Some(entry) = parsed {
            entries.push(entry);
        }
    }

    if entries.is_empty() {
        let reason = if saw_non_empty {
            "failed to parse process rows from remote ps output"
        } else {
            "remote ps returned no process rows"
        };
        return Err(MonitorError::Unsupported(reason.to_owned()));
    }

    Ok(entries)
}

#[derive(Clone, Copy)]
enum PsFormat {
    Full,
    Compact,
}

fn split_n_fields(line: &str, count: usize) -> Option<(Vec<&str>, &str)> {
    let mut fields = Vec::with_capacity(count);
    let mut rest = line.trim_start();
    for _ in 0..count {
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    if rest.is_empty() {
        return None;
    }
    Some((fields, rest))
}

fn parse_ps_full_line(line: &str) -> Option<ProcessEntry> {
    // pid ppid user stat pcpu pmem rss etime args...
    let (fields, args) = split_n_fields(line, 8)?;
    let pid: u32 = fields[0].parse().ok()?;
    let ppid: Option<u32> = fields[1].parse().ok();
    let user = fields[2].to_owned();
    let state = fields[3].to_owned();
    let cpu_percent = parse_opt_f32(fields[4]);
    let mem_percent = parse_opt_f32(fields[5]);
    let rss_kib = parse_rss_kib(fields[6]);
    let elapsed = Some(fields[7].to_owned()).filter(|s| s != "-");
    let command_line = args.to_owned();
    let command = derive_command_name(&command_line);

    Some(ProcessEntry {
        pid,
        ppid,
        user,
        state,
        cpu_percent,
        mem_percent,
        rss_kib,
        elapsed,
        command,
        command_line,
    })
}

fn parse_ps_compact_line(line: &str) -> Option<ProcessEntry> {
    // BusyBox: pid ppid user stat rss args...
    let (fields, args) = split_n_fields(line, 5)?;
    let pid: u32 = fields[0].parse().ok()?;
    let ppid: Option<u32> = fields[1].parse().ok();
    let user = fields[2].to_owned();
    let state = fields[3].to_owned();
    let rss_kib = parse_rss_kib(fields[4]);
    let command_line = args.to_owned();
    let command = derive_command_name(&command_line);

    Some(ProcessEntry {
        pid,
        ppid,
        user,
        state,
        cpu_percent: None,
        mem_percent: None,
        rss_kib,
        elapsed: None,
        command,
        command_line,
    })
}

fn parse_opt_f32(token: &str) -> Option<f32> {
    let parsed: f32 = token.parse().ok()?;
    if parsed.is_finite() && parsed >= 0.0 {
        Some(parsed)
    } else {
        None
    }
}

/// Parses RSS in KiB, accepting plain integers as well as BusyBox suffixes like `12m` or `4096k`.
fn parse_rss_kib(token: &str) -> Option<u64> {
    if let Ok(plain) = token.parse::<u64>() {
        return Some(plain);
    }
    let lower = token.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('k') {
        num.parse::<u64>().ok()
    } else if let Some(num) = lower.strip_suffix('m') {
        num.parse::<u64>().ok().map(|v| v.saturating_mul(1024))
    } else if let Some(num) = lower.strip_suffix('g') {
        num.parse::<u64>()
            .ok()
            .map(|v| v.saturating_mul(1024 * 1024))
    } else {
        None
    }
}

fn derive_command_name(command_line: &str) -> String {
    let first = command_line.split_whitespace().next().unwrap_or("");
    if first.starts_with('[') && first.ends_with(']') {
        return first.to_owned();
    }
    let cleaned = first.trim_start_matches('-');
    cleaned
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(first)
        .to_owned()
}

// ---------------------------------------------------------------------------
// Container Monitoring & Management — Docker / Podman (R2)
// ---------------------------------------------------------------------------

/// User preference for selecting a container runtime on a remote host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContainerEnginePreference {
    /// Detect `docker` first, then `podman`.
    #[default]
    Auto,
    /// Require `docker`.
    Docker,
    /// Require `podman`.
    Podman,
}

/// Concrete container engine detected or chosen for a remote host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerEngine {
    /// Docker CLI (`docker`).
    Docker,
    /// Podman CLI (`podman`).
    Podman,
}

impl ContainerEngine {
    /// Executable name invoked on the remote host.
    #[must_use]
    pub const fn cli_name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

/// Explicit privilege mode for container probing and actions on Linux non-root accounts (R2).
///
/// Never escalates silently: `CurrentUser` never invokes `sudo`, and `Sudo` is only used
/// when explicitly selected by the user for the current session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContainerPrivilege {
    /// Invoke the container CLI directly as the logged-in SSH user.
    #[default]
    CurrentUser,
    /// Invoke the container CLI via `sudo` (non-interactive probes/actions use `sudo -n`).
    Sudo,
}

impl ContainerPrivilege {
    /// Human-readable short label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CurrentUser => "current user",
            Self::Sudo => "sudo",
        }
    }

    const fn non_interactive_prefix(self) -> &'static str {
        match self {
            Self::CurrentUser => "",
            Self::Sudo => "sudo -n ",
        }
    }

    const fn interactive_prefix(self) -> &'static str {
        match self {
            Self::CurrentUser => "",
            Self::Sudo => "sudo ",
        }
    }
}

/// Summary of one container from `docker ps -a` or `podman ps -a`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerInfo {
    /// Container identifier.
    pub id: String,
    /// Display name (leading `/` stripped).
    pub name: String,
    /// Image reference.
    pub image: String,
    /// Normalized state (e.g. `running`, `exited`, `paused`, `created`).
    pub state: String,
    /// Human-readable status text (e.g. `Up 2 hours`).
    pub status: String,
    /// Published ports summary.
    pub ports: String,
    /// Creation time or relative age string.
    pub created: String,
}

/// Summary of one container image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerImage {
    /// Image identifier.
    pub id: String,
    /// Repository name (or `<none>`).
    pub repository: String,
    /// Tag (or `<none>`).
    pub tag: String,
    /// Human-readable image size.
    pub size: String,
    /// Creation time or age string.
    pub created: String,
}

/// Summary of one container network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerNetwork {
    /// Network identifier.
    pub id: String,
    /// Network name.
    pub name: String,
    /// Driver name (e.g. `bridge`, `host`, `overlay`).
    pub driver: String,
    /// Scope (e.g. `local`, `swarm`).
    pub scope: String,
}

/// Summary of one container volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerVolume {
    /// Volume name.
    pub name: String,
    /// Driver name (e.g. `local`).
    pub driver: String,
    /// Mountpoint on the host, when reported.
    pub mountpoint: String,
}

/// Combined read-only snapshot of containers, images, networks, and volumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerOverview {
    /// Which engine produced this snapshot.
    pub engine: ContainerEngine,
    /// Which explicit privilege mode was used.
    pub privilege: ContainerPrivilege,
    /// Containers (`ps -a`).
    pub containers: Vec<ContainerInfo>,
    /// Images (`images`).
    pub images: Vec<ContainerImage>,
    /// Networks (`network ls`).
    pub networks: Vec<ContainerNetwork>,
    /// Volumes (`volume ls`).
    pub volumes: Vec<ContainerVolume>,
}

/// Lifecycle actions available on one container row (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerAction {
    /// Start a stopped container (`start`).
    Start,
    /// Gracefully stop a running container (`stop`).
    Stop,
    /// Restart a container (`restart`).
    Restart,
    /// Immediately kill a container (`kill`) — requires explicit confirmation.
    ForceStop,
    /// Remove a container (`rm -f`) — requires explicit confirmation.
    Remove,
}

impl ContainerAction {
    /// Whether this action is destructive and must be gated by a confirmation dialog (R2).
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, Self::ForceStop | Self::Remove)
    }
}

/// Builds the single-shot read-only overview probe for Docker/Podman with explicit privilege.
#[must_use]
pub fn container_overview_command(
    preference: ContainerEnginePreference,
    privilege: ContainerPrivilege,
) -> String {
    let detect = match preference {
        ContainerEnginePreference::Auto => {
            "if command -v docker >/dev/null 2>&1; then ENGINE=docker; \
             elif command -v podman >/dev/null 2>&1; then ENGINE=podman; fi"
        }
        ContainerEnginePreference::Docker => {
            "if command -v docker >/dev/null 2>&1; then ENGINE=docker; fi"
        }
        ContainerEnginePreference::Podman => {
            "if command -v podman >/dev/null 2>&1; then ENGINE=podman; fi"
        }
    };
    let prefix = privilege.non_interactive_prefix();
    format!(
        "ENGINE=''; {detect}; \
         if [ -z \"$ENGINE\" ]; then printf -- '---SL:CTR-MISSING---\\n'; exit 0; fi; \
         printf -- '---SL:CTR-ENGINE---\\n%s\\n' \"$ENGINE\"; \
         printf -- '---SL:CTR-PS---\\n'; \
         if ! {prefix}\"$ENGINE\" ps -a --format '{{{{json .}}}}'; then \
           printf -- '\\n---SL:CTR-PS-ERR---\\n'; exit 0; \
         fi; \
         printf -- '\\n---SL:CTR-IMAGES---\\n'; \
         {prefix}\"$ENGINE\" images --format '{{{{json .}}}}' 2>/dev/null || true; \
         printf -- '\\n---SL:CTR-NETWORKS---\\n'; \
         {prefix}\"$ENGINE\" network ls --format '{{{{json .}}}}' 2>/dev/null || true; \
         printf -- '\\n---SL:CTR-VOLUMES---\\n'; \
         {prefix}\"$ENGINE\" volume ls --format '{{{{json .}}}}' 2>/dev/null || true; \
         printf -- '\\n---SL:CTR-END---\\n'"
    )
}

/// Parses output produced by [`container_overview_command`] into a [`ContainerOverview`].
///
/// Handles both Docker NDJSON (`--format '{{json .}}'`) and Podman JSON array or NDJSON
/// schemas, and classifies missing engines, permission failures, and stopped daemons.
///
/// # Errors
///
/// Returns [`MonitorError::EngineNotFound`], [`MonitorError::PermissionDenied`],
/// [`MonitorError::DaemonUnavailable`], [`MonitorError::CommandFailed`], or
/// [`MonitorError::Unsupported`].
pub fn parse_container_overview(
    output: &str,
    preference: ContainerEnginePreference,
    privilege: ContainerPrivilege,
) -> Result<ContainerOverview, MonitorError> {
    parse_container_overview_with_stderr(output, "", preference, privilege)
}

/// Parses stdout and stderr produced by [`container_overview_command`] into a
/// [`ContainerOverview`].
///
/// Keeping stderr separate from stdout prevents harmless CLI warnings (such as rootless
/// Podman `WARN[0000]` lines) from corrupting the JSON section while preserving stderr
/// diagnostics when `ps` exits non-zero.
///
/// # Errors
///
/// Returns [`MonitorError::EngineNotFound`], [`MonitorError::PermissionDenied`],
/// [`MonitorError::DaemonUnavailable`], [`MonitorError::CommandFailed`], or
/// [`MonitorError::Unsupported`].
pub fn parse_container_overview_with_stderr(
    stdout: &str,
    stderr: &str,
    preference: ContainerEnginePreference,
    privilege: ContainerPrivilege,
) -> Result<ContainerOverview, MonitorError> {
    let sections = split_sections(stdout);
    if sections.is_empty() {
        return Err(MonitorError::Unsupported(
            "remote host did not return container probe markers".to_owned(),
        ));
    }
    if sections.contains_key("CTR-MISSING") {
        return Err(MonitorError::EngineNotFound { preference });
    }
    let engine = match sections
        .get("CTR-ENGINE")
        .and_then(|s| first_non_empty_line(s))
    {
        Some("docker") => ContainerEngine::Docker,
        Some("podman") => ContainerEngine::Podman,
        _ => {
            return Err(MonitorError::Unsupported(
                "unrecognized container engine in remote probe output".to_owned(),
            ));
        }
    };

    let ps_raw = sections.get("CTR-PS").map(String::as_str).unwrap_or("");
    if sections.contains_key("CTR-PS-ERR") {
        let diag = sanitize_diagnostic(stderr, ps_raw);
        return Err(classify_container_error(engine, privilege, &diag));
    }

    container_overview_from_outputs(
        engine,
        privilege,
        ps_raw,
        sections.get("CTR-IMAGES").map(String::as_str),
        sections.get("CTR-NETWORKS").map(String::as_str),
        sections.get("CTR-VOLUMES").map(String::as_str),
    )
}

/// Builds a [`ContainerOverview`] from the raw stdout of the four listing commands
/// (see [`ContainerListing`]), each in Docker NDJSON or Podman JSON array form.
///
/// The container listing must parse; an image, network, or volume listing that is
/// missing (`None`) or malformed yields an empty list, matching the remote probe.
///
/// # Errors
///
/// Returns [`MonitorError::CommandFailed`] when the container listing is malformed JSON.
pub fn container_overview_from_outputs(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    containers: &str,
    images: Option<&str>,
    networks: Option<&str>,
    volumes: Option<&str>,
) -> Result<ContainerOverview, MonitorError> {
    let containers = parse_json_records(containers)?
        .into_iter()
        .filter_map(parse_container_value)
        .collect();
    let images = images
        .and_then(|raw| parse_json_records(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(parse_image_value)
        .collect();
    let networks = networks
        .and_then(|raw| parse_json_records(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(parse_network_value)
        .collect();
    let volumes = volumes
        .and_then(|raw| parse_json_records(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(parse_volume_value)
        .collect();

    Ok(ContainerOverview {
        engine,
        privilege,
        containers,
        images,
        networks,
        volumes,
    })
}

/// Classifies a failed container CLI invocation's diagnostic into a [`MonitorError`].
///
/// Permission problems map to [`MonitorError::PermissionDenied`], an unreachable or
/// stopped daemon to [`MonitorError::DaemonUnavailable`], and anything else to
/// [`MonitorError::CommandFailed`].
#[must_use]
pub fn classify_container_error(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    raw: &str,
) -> MonitorError {
    let detail = sanitize_diagnostic(raw, "");
    let lower = detail.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("password is required")
        || lower.contains("not in the sudoers")
        || lower.contains("not allowed to execute")
        || lower.contains("a terminal is required")
    {
        return MonitorError::PermissionDenied {
            engine,
            privilege,
            detail,
        };
    }
    if lower.contains("cannot connect to the docker daemon")
        || lower.contains("is the docker daemon running")
        || lower.contains("connection refused")
        || lower.contains("cannot connect to podman")
        || lower.contains("no such file or directory")
        || lower.contains("error during connect")
        || lower.contains("pipe/docker_engine")
        || lower.contains("the system cannot find the file specified")
    {
        return MonitorError::DaemonUnavailable { engine, detail };
    }
    MonitorError::CommandFailed {
        detail: if detail.is_empty() {
            format!("{} ps failed", engine.cli_name())
        } else {
            detail
        },
    }
}

fn parse_json_records(raw: &str) -> Result<Vec<Value>, MonitorError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let value: Value =
            serde_json::from_str(trimmed).map_err(|error| MonitorError::CommandFailed {
                detail: format!("malformed container JSON array: {error}"),
            })?;
        return match value {
            Value::Array(items) => Ok(items),
            other => Ok(vec![other]),
        };
    }
    let mut records = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed: Value =
            serde_json::from_str(line).map_err(|error| MonitorError::CommandFailed {
                detail: format!("malformed container JSON line: {error}"),
            })?;
        records.push(parsed);
    }
    Ok(records)
}

fn parse_container_value(value: Value) -> Option<ContainerInfo> {
    let obj = value.as_object()?;
    let id = str_field(obj, &["ID", "Id", "id"])?;
    let name = match obj.get("Names").or_else(|| obj.get("Name")) {
        Some(Value::String(s)) => s.trim_start_matches('/').to_owned(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim_start_matches('/'))
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    };
    let image = str_field(obj, &["Image", "image"]).unwrap_or_default();
    let state = str_field(obj, &["State", "state"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    let status = str_field(obj, &["Status", "status"]).unwrap_or_else(|| state.clone());
    let ports = match obj.get("Ports").or_else(|| obj.get("ports")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => format_podman_ports(arr),
        _ => String::new(),
    };
    let created =
        str_field(obj, &["RunningFor", "CreatedAt", "CreatedHuman", "Created"]).unwrap_or_default();

    Some(ContainerInfo {
        id,
        name,
        image,
        state,
        status,
        ports,
        created,
    })
}

fn format_podman_ports(ports: &[Value]) -> String {
    let mut parts = Vec::new();
    for item in ports {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let host_ip = obj.get("host_ip").and_then(Value::as_str).unwrap_or("");
        let host_port = obj.get("host_port").and_then(Value::as_u64);
        let container_port = obj.get("container_port").and_then(Value::as_u64);
        let proto = obj.get("protocol").and_then(Value::as_str).unwrap_or("tcp");
        match (host_port, container_port) {
            (Some(hp), Some(cp)) if hp > 0 => {
                if host_ip.is_empty() {
                    parts.push(format!("{hp}->{cp}/{proto}"));
                } else {
                    parts.push(format!("{host_ip}:{hp}->{cp}/{proto}"));
                }
            }
            (_, Some(cp)) => parts.push(format!("{cp}/{proto}")),
            _ => {}
        }
    }
    parts.join(", ")
}

fn parse_image_value(value: Value) -> Option<ContainerImage> {
    let obj = value.as_object()?;
    let id = str_field(obj, &["ID", "Id", "id"])?;
    let (mut repository, mut tag) = (
        str_field(obj, &["Repository", "repository"]).unwrap_or_default(),
        str_field(obj, &["Tag", "tag"]).unwrap_or_default(),
    );
    if repository.is_empty()
        && let Some(Value::Array(names)) = obj.get("Names").or_else(|| obj.get("RepoTags"))
        && let Some(first) = names.iter().find_map(Value::as_str)
    {
        if let Some((repo, t)) = first.rsplit_once(':')
            && !t.contains('/')
        {
            repository = repo.to_owned();
            tag = t.to_owned();
        } else {
            repository = first.to_owned();
        }
    }
    if repository.is_empty() {
        repository = "<none>".to_owned();
    }
    if tag.is_empty() {
        tag = "<none>".to_owned();
    }
    let size = match obj.get("Size").or_else(|| obj.get("size")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.as_u64().map(format_compact_bytes).unwrap_or_default(),
        _ => String::new(),
    };
    let created = str_field(obj, &["CreatedSince", "CreatedAt", "Created"]).unwrap_or_default();

    Some(ContainerImage {
        id,
        repository,
        tag,
        size,
        created,
    })
}

fn parse_network_value(value: Value) -> Option<ContainerNetwork> {
    let obj = value.as_object()?;
    let name = str_field(obj, &["Name", "name"])?;
    let id = str_field(obj, &["ID", "Id", "id"]).unwrap_or_default();
    let driver = str_field(obj, &["Driver", "driver"]).unwrap_or_default();
    let scope = str_field(obj, &["Scope", "scope"]).unwrap_or_default();
    Some(ContainerNetwork {
        id,
        name,
        driver,
        scope,
    })
}

fn parse_volume_value(value: Value) -> Option<ContainerVolume> {
    let obj = value.as_object()?;
    let name = str_field(obj, &["Name", "name"])?;
    let driver = str_field(obj, &["Driver", "driver"]).unwrap_or_default();
    let mountpoint = str_field(obj, &["Mountpoint", "mountpoint"]).unwrap_or_default();
    Some(ContainerVolume {
        name,
        driver,
        mountpoint,
    })
}

fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        match obj.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => return Some(s.clone()),
            Some(Value::Number(n)) => return Some(n.to_string()),
            _ => {}
        }
    }
    None
}

fn format_compact_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut idx = 0usize;
    while value >= 1024.0 && idx + 1 < UNITS.len() {
        value /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

/// Validates a container/image ID or name before interpolating into a remote shell command.
///
/// Rejects empty values, leading `-` (CLI flag injection), whitespace, control characters,
/// and shell metacharacters.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `reference` fails validation.
pub fn validate_container_ref(reference: &str) -> Result<(), MonitorError> {
    if reference.is_empty() || reference.len() > 256 {
        return Err(MonitorError::InvalidArgument(
            "container or image identifier must be 1..=256 characters".to_owned(),
        ));
    }
    if reference.starts_with('-') {
        return Err(MonitorError::InvalidArgument(
            "container or image identifier must not start with '-'".to_owned(),
        ));
    }
    if !reference
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/' | b'@'))
    {
        return Err(MonitorError::InvalidArgument(format!(
            "container or image identifier contains disallowed characters: '{reference}'"
        )));
    }
    Ok(())
}

fn shell_single_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Script run by `sh -c` inside a container when no explicit shell is requested:
/// prefer `bash`, fall back to POSIX `sh`.
pub const DEFAULT_CONTAINER_SHELL_SCRIPT: &str =
    "command -v bash >/dev/null 2>&1 && exec bash || exec sh";

fn validate_container_shell(explicit: &str) -> Result<(), MonitorError> {
    if explicit.is_empty()
        || explicit.starts_with('-')
        || !explicit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
    {
        return Err(MonitorError::InvalidArgument(format!(
            "invalid container shell path: '{explicit}'"
        )));
    }
    Ok(())
}

/// One read-only listing that makes up a [`ContainerOverview`], for engines invoked
/// directly as a program (argv) rather than through a remote shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerListing {
    /// `ps -a` — all containers.
    Containers,
    /// `images`.
    Images,
    /// `network ls`.
    Networks,
    /// `volume ls`.
    Volumes,
}

impl ContainerListing {
    /// Every listing, in the order the overview is assembled.
    pub const ALL: [Self; 4] = [
        Self::Containers,
        Self::Images,
        Self::Networks,
        Self::Volumes,
    ];

    /// Arguments after the engine program, emitting one JSON record per line.
    #[must_use]
    pub const fn args(self) -> &'static [&'static str] {
        match self {
            Self::Containers => &["ps", "-a", "--format", "{{json .}}"],
            Self::Images => &["images", "--format", "{{json .}}"],
            Self::Networks => &["network", "ls", "--format", "{{json .}}"],
            Self::Volumes => &["volume", "ls", "--format", "{{json .}}"],
        }
    }
}

/// Builds the argv (after the engine program) of a container lifecycle action.
///
/// The identifier is validated exactly as for the shell form and passed as its own
/// argument, so no shell ever interprets it.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` is invalid.
pub fn container_action_args(
    action: ContainerAction,
    container_id: &str,
) -> Result<Vec<String>, MonitorError> {
    validate_container_ref(container_id)?;
    let verb: &[&str] = match action {
        ContainerAction::Start => &["start"],
        ContainerAction::Stop => &["stop"],
        ContainerAction::Restart => &["restart"],
        ContainerAction::ForceStop => &["kill"],
        ContainerAction::Remove => &["rm", "-f"],
    };
    Ok(verb
        .iter()
        .map(|part| (*part).to_owned())
        .chain(std::iter::once(container_id.to_owned()))
        .collect())
}

/// Builds the argv (after the engine program) that removes an image (`rmi`).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `image_id` is invalid.
pub fn image_remove_args(image_id: &str) -> Result<Vec<String>, MonitorError> {
    validate_container_ref(image_id)?;
    Ok(vec!["rmi".to_owned(), image_id.to_owned()])
}

/// Builds the argv (after the engine program) that shows a container's logs in a
/// terminal.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` is invalid.
pub fn container_logs_args(
    container_id: &str,
    tail: u32,
    follow: bool,
) -> Result<Vec<String>, MonitorError> {
    validate_container_ref(container_id)?;
    let mut args = vec!["logs".to_owned(), "--tail".to_owned(), tail.to_string()];
    if follow {
        args.push("-f".to_owned());
    }
    args.push(container_id.to_owned());
    Ok(args)
}

/// Builds the argv (after the engine program) that opens an interactive shell inside
/// a container in a terminal.
///
/// When `shell` is `None`, runs `sh -c` with [`DEFAULT_CONTAINER_SHELL_SCRIPT`] so
/// `bash` is preferred when the container has it.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` or `shell` is invalid.
pub fn container_shell_args(
    container_id: &str,
    shell: Option<&str>,
) -> Result<Vec<String>, MonitorError> {
    validate_container_ref(container_id)?;
    let mut args = vec!["exec".to_owned(), "-it".to_owned(), container_id.to_owned()];
    match shell {
        Some(explicit) => {
            validate_container_shell(explicit)?;
            args.push(explicit.to_owned());
        }
        None => {
            args.push("sh".to_owned());
            args.push("-c".to_owned());
            args.push(DEFAULT_CONTAINER_SHELL_SCRIPT.to_owned());
        }
    }
    Ok(args)
}

/// Builds a non-interactive container lifecycle management command (start/stop/restart/kill/rm).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` is invalid.
pub fn container_action_command(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    action: ContainerAction,
    container_id: &str,
) -> Result<String, MonitorError> {
    validate_container_ref(container_id)?;
    let verb = match action {
        ContainerAction::Start => "start",
        ContainerAction::Stop => "stop",
        ContainerAction::Restart => "restart",
        ContainerAction::ForceStop => "kill",
        ContainerAction::Remove => "rm -f",
    };
    Ok(format!(
        "{}{} {verb} {}",
        privilege.non_interactive_prefix(),
        engine.cli_name(),
        shell_single_quote(container_id)
    ))
}

/// Builds a non-interactive command to remove an image (`rmi`).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `image_id` is invalid.
pub fn image_remove_command(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    image_id: &str,
) -> Result<String, MonitorError> {
    validate_container_ref(image_id)?;
    Ok(format!(
        "{}{} rmi {}",
        privilege.non_interactive_prefix(),
        engine.cli_name(),
        shell_single_quote(image_id)
    ))
}

/// Builds an interactive terminal command to view container logs (R2).
///
/// Uses `sudo` (without `-n`) when `privilege == Sudo` so the user can authenticate
/// interactively in the terminal if required.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` is invalid.
pub fn container_logs_command(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    container_id: &str,
    tail: u32,
    follow: bool,
) -> Result<String, MonitorError> {
    validate_container_ref(container_id)?;
    let follow_flag = if follow { " -f" } else { "" };
    Ok(format!(
        "{}{} logs --tail {tail}{follow_flag} {}",
        privilege.interactive_prefix(),
        engine.cli_name(),
        shell_single_quote(container_id)
    ))
}

/// Builds an interactive terminal command to attach an interactive shell inside a container (R2).
///
/// When `shell` is `None`, automatically picks `bash` when available in the container and
/// falls back to POSIX `sh`.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_id` or `shell` is invalid.
pub fn container_shell_command(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    container_id: &str,
    shell: Option<&str>,
) -> Result<String, MonitorError> {
    validate_container_ref(container_id)?;
    let target_shell = match shell {
        Some(explicit) => {
            validate_container_shell(explicit)?;
            shell_single_quote(explicit)
        }
        None => format!("sh -c '{DEFAULT_CONTAINER_SHELL_SCRIPT}'"),
    };
    Ok(format!(
        "{}{} exec -it {} {target_shell}",
        privilege.interactive_prefix(),
        engine.cli_name(),
        shell_single_quote(container_id)
    ))
}

/// Current wall-clock time in Unix milliseconds (`0` if the clock is before the epoch).
#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Collapses a command diagnostic into one printable line of at most 512 characters.
///
/// Uses `primary` unless it is blank, then `secondary`; drops probe marker lines and
/// control characters.
#[must_use]
pub fn sanitize_diagnostic(primary: &str, secondary: &str) -> String {
    let source = if !primary.trim().is_empty() {
        primary
    } else {
        secondary
    };
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("---SL:"))
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(512)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_LINUX_T1: &str = "\
---SL:HOST---
prod-web-01
---SL:UNAME---
Linux 6.8.0-45-generic x86_64
---SL:OS---
NAME=\"Ubuntu\"
VERSION_ID=\"24.04\"
PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"
---SL:UPTIME---
86412.55 340000.12
---SL:LOADAVG---
0.42 0.35 0.28 2/314 9821
---SL:STAT---
cpu  1000 100 400 8000 500 0 0 0 0 0
---SL:MEMINFO---
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
Buffers:          512000 kB
Cached:          4096000 kB
SwapTotal:       2097152 kB
SwapFree:        1572864 kB
---SL:NETDEV---
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000000    1000    0    0    0     0          0         0  1000000    1000    0    0    0     0       0          0
  eth0:104857600   5000    0    0    0     0          0         0 52428800    4000    0    0    0     0       0          0
---SL:DF---
Filesystem     1024-blocks      Used Available Capacity Mounted on
/dev/sda1        104857600  41943040  62914560      40% /
/dev/mapper/vg-data
                  52428800  26214400  26214400      50% /mnt/my data
tmpfs                    0         0         0        - /dev/empty
---SL:END---
";

    const SAMPLE_LINUX_T2: &str = "\
---SL:HOST---
prod-web-01
---SL:UNAME---
Linux 6.8.0-45-generic x86_64
---SL:OS---
PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"
---SL:UPTIME---
86414.55 340001.12
---SL:LOADAVG---
0.60 0.40 0.30 3/314 9900
---SL:STAT---
cpu  1150 100 450 8250 550 0 0 0 0 0
---SL:MEMINFO---
MemTotal:       16384000 kB
MemAvailable:    4096000 kB
SwapTotal:       2097152 kB
SwapFree:        1048576 kB
---SL:NETDEV---
Inter-|   Receive | Transmit
  eth0:105857600   5100    0    0    0     0          0         0 52928800    4100    0    0    0     0       0          0
    lo: 1000000    1000    0    0    0     0          0         0  1000000    1000    0    0    0     0       0          0
---SL:DF---
Filesystem     1024-blocks      Used Available Capacity Mounted on
/dev/sda1        104857600  41943040  62914560      40% /
---SL:END---
";

    #[test]
    fn resource_probe_parses_linux_sample_and_computes_deltas_and_history_gaps() {
        let s1 = parse_resource_sample(SAMPLE_LINUX_T1, 10_000).expect("parse sample 1");
        assert_eq!(s1.host.hostname.as_deref(), Some("prod-web-01"));
        assert_eq!(s1.host.os_name.as_deref(), Some("Ubuntu 24.04.1 LTS"));
        assert_eq!(s1.host.kernel.as_deref(), Some("Linux 6.8.0-45-generic"));
        assert_eq!(s1.host.arch.as_deref(), Some("x86_64"));
        assert_eq!(s1.host.uptime_secs, Some(86_412));
        assert_eq!(s1.host.load_avg, Some([0.42, 0.35, 0.28]));
        assert_eq!(
            s1.disks.len(),
            2,
            "0-byte mount skipped, wrapped line parsed"
        );
        assert_eq!(s1.disks[0].mount_point, "/");
        assert!((s1.disks[0].usage_percent - 40.0).abs() < 0.01);
        assert_eq!(s1.disks[1].mount_point, "/mnt/my data");
        assert!((s1.disks[1].usage_percent - 50.0).abs() < 0.01);
        assert_eq!(s1.net.len(), 2);
        assert_eq!(s1.net[1].name, "eth0");
        assert_eq!(s1.net[1].rx_bytes, 104_857_600);
        assert_eq!(s1.net[1].tx_bytes, 52_428_800);

        let mut sampler = ResourceSampler::new(4);
        let snap1 = sampler.record_sample(s1);
        assert_eq!(
            snap1.cpu_percent, None,
            "first sample has no CPU delta and must not fabricate 0%"
        );
        assert!(snap1.net.iter().all(|n| n.rx_bytes_per_sec.is_none()));
        let mem1 = snap1.memory.expect("memory present");
        assert!((mem1.usage_percent - 50.0).abs() < 0.01);
        let swap1 = snap1.swap.expect("swap present");
        assert!((swap1.usage_percent - 25.0).abs() < 0.01);

        let s2 = parse_resource_sample(SAMPLE_LINUX_T2, 12_000).expect("parse sample 2");
        let snap2 = sampler.record_sample(s2);
        // CPU delta: active += 150 + 50 = 200; idle += 250 + 50 = 300; total += 500 -> 40.0%
        let cpu = snap2.cpu_percent.expect("second sample computes CPU%");
        assert!((cpu - 40.0).abs() < 0.01, "expected 40%, got {cpu}");
        let eth0 = snap2
            .net
            .iter()
            .find(|n| n.name == "eth0")
            .expect("eth0 present");
        // Over 2.0 seconds: rx +1_000_000 -> 500_000 B/s; tx +500_000 -> 250_000 B/s.
        assert!((eth0.rx_bytes_per_sec.unwrap() - 500_000.0).abs() < 1.0);
        assert!((eth0.tx_bytes_per_sec.unwrap() - 250_000.0).abs() < 1.0);

        // Recording a gap clears delta baseline and appends an explicit None point.
        sampler.record_gap(14_000);
        assert_eq!(sampler.history().len(), 3);
        let gap = sampler.history().back().unwrap();
        assert_eq!(gap.cpu_percent, None);
        assert_eq!(gap.memory_percent, None);
        assert!(gap.net_rates.is_empty());

        // First sample after a gap must not compute an artificial delta across the outage.
        let s3 = parse_resource_sample(SAMPLE_LINUX_T2, 16_000).expect("parse sample 3");
        let snap3 = sampler.record_sample(s3);
        assert_eq!(snap3.cpu_percent, None);
    }

    #[test]
    fn resource_probe_handles_dropbear_minimal_host_and_rejects_malformed_output() {
        let dropbear = "\
---SL:HOST---
openwrt-router
---SL:UNAME---
Linux 5.15.137 mips
---SL:OS---
---SL:UPTIME---
---SL:LOADAVG---
---SL:STAT---
cpu  200 0 100 700
---SL:MEMINFO---
MemTotal:       131072 kB
MemFree:         32768 kB
Buffers:         16384 kB
Cached:          16384 kB
SwapTotal:           0 kB
SwapFree:            0 kB
---SL:NETDEV---
---SL:DF---
---SL:END---
";
        let sample = parse_resource_sample(dropbear, 1000).expect("minimal Dropbear parses");
        assert_eq!(sample.host.hostname.as_deref(), Some("openwrt-router"));
        assert_eq!(sample.host.os_name, None);
        assert_eq!(sample.host.uptime_secs, None);
        assert_eq!(sample.host.load_avg, None);
        assert!(sample.cpu.is_some());
        let mem = sample
            .memory
            .expect("falls back to MemFree+Buffers+Cached when MemAvailable is absent");
        assert!((mem.usage_percent - 50.0).abs() < 0.01);
        assert_eq!(sample.swap, None, "SwapTotal=0 omits swap cleanly");
        assert!(sample.disks.is_empty());
        assert!(sample.net.is_empty());

        // Counter wrap / reset yields None rate instead of bogus spike or zero.
        let mut s_prev = sample.clone();
        s_prev.net.push(NetInterfaceCounter {
            name: "eth0".to_owned(),
            rx_bytes: 1000,
            tx_bytes: 2000,
        });
        let mut s_curr = sample;
        s_curr.captured_at_ms = 2000;
        s_curr.net.push(NetInterfaceCounter {
            name: "eth0".to_owned(),
            rx_bytes: 500, // reset
            tx_bytes: 2500,
        });
        let snap = compute_resource_snapshot(Some(&s_prev), &s_curr);
        assert_eq!(snap.net[0].rx_bytes_per_sec, None);
        assert!((snap.net[0].tx_bytes_per_sec.unwrap() - 500.0).abs() < 0.1);

        // Windows/restricted/malformed output must report Unsupported.
        assert!(matches!(
            parse_resource_sample("'printf' is not recognized as an internal command\n", 1000),
            Err(MonitorError::Unsupported(_))
        ));
        assert!(matches!(
            parse_resource_sample("---SL:HOST---\n---SL:END---\n", 1000),
            Err(MonitorError::Unsupported(_))
        ));
    }

    #[test]
    fn process_parser_handles_full_compact_and_malformed_outputs() {
        let gnu_ps = "\
---SL:PS-FULL---
    1     0 root                             Ss    0.0  0.1  12480 5-02:11:03 /sbin/init splash
  421     1 www-data                         S    12.5  3.4 131072   01:15:22 /usr/sbin/nginx -g daemon off;
   12     2 root                             I     0.0  0.0      0 5-02:11:03 [kworker/0:1-events]
";
        let list = parse_processes(gnu_ps).expect("parse GNU ps");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].pid, 1);
        assert_eq!(list[0].command, "init");
        assert_eq!(list[0].command_line, "/sbin/init splash");
        assert_eq!(list[1].pid, 421);
        assert_eq!(list[1].user, "www-data");
        assert_eq!(list[1].cpu_percent, Some(12.5));
        assert_eq!(list[1].mem_percent, Some(3.4));
        assert_eq!(list[1].rss_kib, Some(131_072));
        assert_eq!(list[1].command, "nginx");
        assert_eq!(list[1].command_line, "/usr/sbin/nginx -g daemon off;");
        assert_eq!(list[2].command, "[kworker/0:1-events]");

        let busybox_ps = "\
---SL:PS-COMPACT---
PID   PPID USER     STAT   RSS COMMAND
    1    0 root     S     1024 /sbin/init
   42    1 root     S      12m /usr/bin/dropbear -F
";
        let compact = parse_processes(busybox_ps).expect("parse BusyBox compact ps");
        assert_eq!(compact.len(), 2);
        assert_eq!(compact[1].pid, 42);
        assert_eq!(compact[1].rss_kib, Some(12 * 1024));
        assert_eq!(compact[1].cpu_percent, None);
        assert_eq!(compact[1].command, "dropbear");

        assert!(matches!(
            parse_processes("---SL:PS-UNSUPPORTED---\n"),
            Err(MonitorError::Unsupported(_))
        ));
        assert!(matches!(
            parse_processes("garbage line without pid\n"),
            Err(MonitorError::Unsupported(_))
        ));

        assert_eq!(
            process_signal_command(421, ProcessSignal::Term).unwrap(),
            "kill -TERM 421"
        );
        assert_eq!(
            process_signal_command(421, ProcessSignal::Kill).unwrap(),
            "kill -KILL 421"
        );
        assert!(ProcessSignal::Kill.requires_confirmation());
        assert!(!ProcessSignal::Term.requires_confirmation());
        assert!(matches!(
            process_signal_command(0, ProcessSignal::Term),
            Err(MonitorError::InvalidArgument(_))
        ));
    }

    #[test]
    fn container_parser_supports_docker_ndjson_podman_arrays_and_failure_modes() {
        let docker_out = r#"---SL:CTR-ENGINE---
docker
---SL:CTR-PS---
{"ID":"a1b2c3d4e5f6","Names":"web-frontend","Image":"nginx:1.27","State":"running","Status":"Up 3 hours","Ports":"0.0.0.0:80->80/tcp","RunningFor":"3 days ago"}
{"ID":"f6e5d4c3b2a1","Names":"db-backup","Image":"postgres:16","State":"exited","Status":"Exited (0) 2 hours ago","Ports":"","RunningFor":"1 week ago"}
---SL:CTR-IMAGES---
{"ID":"sha256:1111","Repository":"nginx","Tag":"1.27","Size":"187MB","CreatedSince":"2 weeks ago"}
---SL:CTR-NETWORKS---
{"ID":"net1","Name":"bridge","Driver":"bridge","Scope":"local"}
---SL:CTR-VOLUMES---
{"Name":"pgdata","Driver":"local","Mountpoint":"/var/lib/docker/volumes/pgdata/_data"}
---SL:CTR-END---
"#;
        let overview = parse_container_overview(
            docker_out,
            ContainerEnginePreference::Auto,
            ContainerPrivilege::CurrentUser,
        )
        .expect("parse docker overview");
        assert_eq!(overview.engine, ContainerEngine::Docker);
        assert_eq!(overview.privilege, ContainerPrivilege::CurrentUser);
        assert_eq!(overview.containers.len(), 2);
        assert_eq!(overview.containers[0].name, "web-frontend");
        assert_eq!(overview.containers[0].state, "running");
        assert_eq!(overview.images.len(), 1);
        assert_eq!(overview.images[0].repository, "nginx");
        assert_eq!(overview.networks.len(), 1);
        assert_eq!(overview.volumes.len(), 1);
        assert_eq!(overview.volumes[0].name, "pgdata");

        // Podman array output with Names array, structured Ports, and numeric image Size.
        let podman_out = r#"---SL:CTR-ENGINE---
podman
---SL:CTR-PS---
[{"Id":"p01","Names":["/api-server"],"Image":"docker.io/library/redis:7","State":"running","Status":"Up 10 minutes","Ports":[{"host_ip":"127.0.0.1","host_port":6379,"container_port":6379,"protocol":"tcp"}]}]
---SL:CTR-IMAGES---
[{"Id":"img01","Names":["docker.io/library/redis:7"],"Size":136314880,"Created":"2026-12-01"}]
---SL:CTR-NETWORKS---
[{"id":"n01","name":"podman","driver":"bridge"}]
---SL:CTR-VOLUMES---
[{"Name":"cache","Driver":"local","Mountpoint":"/home/ops/.local/share/containers/storage/volumes/cache/_data"}]
---SL:CTR-END---
"#;
        let podman = parse_container_overview(
            podman_out,
            ContainerEnginePreference::Podman,
            ContainerPrivilege::CurrentUser,
        )
        .expect("parse podman overview");
        assert_eq!(podman.engine, ContainerEngine::Podman);
        assert_eq!(podman.containers[0].name, "api-server");
        assert_eq!(podman.containers[0].ports, "127.0.0.1:6379->6379/tcp");
        assert_eq!(podman.images[0].repository, "docker.io/library/redis");
        assert_eq!(podman.images[0].tag, "7");
        assert_eq!(podman.images[0].size, "130.0 MiB");

        // Missing engine.
        assert_eq!(
            parse_container_overview(
                "---SL:CTR-MISSING---\n",
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser
            ),
            Err(MonitorError::EngineNotFound {
                preference: ContainerEnginePreference::Auto
            })
        );

        // Permission denied (non-root without docker group).
        let perm_out = "---SL:CTR-ENGINE---\ndocker\n---SL:CTR-PS---\npermission denied while trying to connect to the Docker daemon socket\n---SL:CTR-PS-ERR---\n";
        assert!(matches!(
            parse_container_overview(
                perm_out,
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser
            ),
            Err(MonitorError::PermissionDenied {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                ..
            })
        ));

        // Sudo password required.
        let sudo_out = "---SL:CTR-ENGINE---\ndocker\n---SL:CTR-PS---\nsudo: a password is required\n---SL:CTR-PS-ERR---\n";
        assert!(matches!(
            parse_container_overview(
                sudo_out,
                ContainerEnginePreference::Docker,
                ContainerPrivilege::Sudo
            ),
            Err(MonitorError::PermissionDenied {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::Sudo,
                ..
            })
        ));

        // Daemon stopped.
        let daemon_out = "---SL:CTR-ENGINE---\ndocker\n---SL:CTR-PS---\nCannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n---SL:CTR-PS-ERR---\n";
        assert!(matches!(
            parse_container_overview(
                daemon_out,
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser
            ),
            Err(MonitorError::DaemonUnavailable {
                engine: ContainerEngine::Docker,
                ..
            })
        ));

        // Malformed JSON.
        let broken = "---SL:CTR-ENGINE---\ndocker\n---SL:CTR-PS---\n{not-json\n---SL:CTR-END---\n";
        assert!(matches!(
            parse_container_overview(
                broken,
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser
            ),
            Err(MonitorError::CommandFailed { .. })
        ));

        // Rootless Podman WARN on stderr must not corrupt valid JSON stdout.
        let podman_with_warn = parse_container_overview_with_stderr(
            podman_out,
            "WARN[0000] \"/\" is not a shared mount, this could cause issues or missing mounts with rootless containers\n",
            ContainerEnginePreference::Podman,
            ContainerPrivilege::CurrentUser,
        )
        .expect("stderr warning must not break valid JSON stdout");
        assert_eq!(podman_with_warn.engine, ContainerEngine::Podman);
        assert_eq!(podman_with_warn.containers.len(), 1);
        assert_eq!(podman_with_warn.containers[0].name, "api-server");

        // `ps` failure with empty stdout CTR-PS and diagnostics on stderr classifies accurately.
        let empty_ps_err = "---SL:CTR-ENGINE---\ndocker\n---SL:CTR-PS---\n---SL:CTR-PS-ERR---\n";
        assert!(matches!(
            parse_container_overview_with_stderr(
                empty_ps_err,
                "permission denied while trying to connect to the Docker daemon socket\n",
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser,
            ),
            Err(MonitorError::PermissionDenied {
                engine: ContainerEngine::Docker,
                privilege: ContainerPrivilege::CurrentUser,
                ..
            })
        ));
        assert!(matches!(
            parse_container_overview_with_stderr(
                empty_ps_err,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n",
                ContainerEnginePreference::Auto,
                ContainerPrivilege::CurrentUser,
            ),
            Err(MonitorError::DaemonUnavailable {
                engine: ContainerEngine::Docker,
                ..
            })
        ));
    }

    #[test]
    fn container_commands_respect_explicit_privilege_and_reject_injection() {
        let user_probe = container_overview_command(
            ContainerEnginePreference::Auto,
            ContainerPrivilege::CurrentUser,
        );
        assert!(
            !user_probe.contains("sudo"),
            "CurrentUser mode must never silently invoke sudo"
        );
        assert!(
            !user_probe.contains("ps -a --format '{{json .}}' 2>&1"),
            "container overview probe must keep ps stderr separated from JSON stdout"
        );
        let sudo_probe =
            container_overview_command(ContainerEnginePreference::Docker, ContainerPrivilege::Sudo);
        assert!(sudo_probe.contains("sudo -n "));

        assert_eq!(
            container_action_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                ContainerAction::Restart,
                "web_01"
            )
            .unwrap(),
            "docker restart 'web_01'"
        );
        assert_eq!(
            container_action_command(
                ContainerEngine::Podman,
                ContainerPrivilege::Sudo,
                ContainerAction::Remove,
                "a1b2c3d4"
            )
            .unwrap(),
            "sudo -n podman rm -f 'a1b2c3d4'"
        );
        assert!(ContainerAction::ForceStop.requires_confirmation());
        assert!(ContainerAction::Remove.requires_confirmation());
        assert!(!ContainerAction::Restart.requires_confirmation());

        assert_eq!(
            container_logs_command(
                ContainerEngine::Docker,
                ContainerPrivilege::Sudo,
                "web-1",
                200,
                true
            )
            .unwrap(),
            "sudo docker logs --tail 200 -f 'web-1'"
        );
        assert_eq!(
            container_shell_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                "web-1",
                Some("/bin/sh")
            )
            .unwrap(),
            "docker exec -it 'web-1' '/bin/sh'"
        );

        // Reject flag injection and shell metacharacters.
        assert!(matches!(
            container_action_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                ContainerAction::Start,
                "--privileged"
            ),
            Err(MonitorError::InvalidArgument(_))
        ));
        assert!(matches!(
            container_action_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                ContainerAction::Stop,
                "abc; rm -rf /"
            ),
            Err(MonitorError::InvalidArgument(_))
        ));
        assert!(matches!(
            container_shell_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                "web-1",
                Some("sh; id")
            ),
            Err(MonitorError::InvalidArgument(_))
        ));
    }

    #[test]
    fn precomputed_snapshots_share_trend_history_and_gap_semantics() {
        let mut sampler = ResourceSampler::new(3);
        let first =
            sampler.record_sample(parse_resource_sample(SAMPLE_LINUX_T1, 1_000).expect("sample"));
        let snapshot = ResourceSnapshot {
            captured_at_ms: 2_000,
            host: HostSystemInfo::default(),
            cpu_percent: Some(12.5),
            cpu_breakdown: None,
            memory: None,
            swap: None,
            disks: Vec::new(),
            net: vec![NetInterfaceRate {
                name: "en0".to_owned(),
                rx_bytes_total: 10,
                tx_bytes_total: 20,
                rx_bytes_per_sec: Some(1.0),
                tx_bytes_per_sec: None,
            }],
        };
        sampler.record_snapshot(&snapshot);
        let history: Vec<_> = sampler.history().iter().cloned().collect();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].captured_at_ms, first.captured_at_ms);
        assert_eq!(history[1].captured_at_ms, 2_000);
        assert_eq!(history[1].cpu_percent, Some(12.5));
        assert_eq!(history[1].memory_percent, None, "missing memory is a gap");
        assert_eq!(
            history[1].net_rates,
            vec![("en0".to_owned(), Some(1.0), None)]
        );

        // The raw baseline was cleared: the next raw sample has no CPU delta.
        let next =
            sampler.record_sample(parse_resource_sample(SAMPLE_LINUX_T1, 3_000).expect("sample"));
        assert_eq!(next.cpu_percent, None);

        // Capacity still bounds the history.
        sampler.record_snapshot(&snapshot);
        assert_eq!(sampler.history().len(), 3);
        assert_eq!(sampler.history()[0].captured_at_ms, 2_000);
    }

    #[test]
    fn process_capabilities_follow_the_platform() {
        let posix = ProcessPlatform::Posix.process_actions();
        assert_eq!(posix, POSIX_PROCESS_ACTIONS);
        assert!(!ProcessPlatform::Posix.supports(ProcessAction::Terminate));
        assert!(ProcessPlatform::Posix.has_load_average());
        assert_eq!(
            ProcessPlatform::Windows.process_actions(),
            [ProcessAction::Terminate]
        );
        assert!(!ProcessPlatform::Windows.supports(ProcessAction::Signal(ProcessSignal::Term)));
        assert!(!ProcessPlatform::Windows.has_load_average());
        let expected = if cfg!(windows) {
            ProcessPlatform::Windows
        } else {
            ProcessPlatform::Posix
        };
        assert_eq!(ProcessPlatform::current(), expected);

        assert!(ProcessAction::Terminate.requires_confirmation());
        assert!(ProcessAction::Signal(ProcessSignal::Kill).requires_confirmation());
        assert!(!ProcessAction::Signal(ProcessSignal::Term).requires_confirmation());
    }

    #[test]
    fn own_pid_init_and_system_critical_names_are_sensitive() {
        assert!(is_sensitive_process(0, "kernel", 999));
        assert!(is_sensitive_process(1, "anything", 999));
        assert!(is_sensitive_process(999, "shellune", 999));
        for name in SENSITIVE_PROCESS_NAMES {
            assert!(is_sensitive_process(4242, name, 999), "{name}");
        }
        assert!(is_sensitive_process(4242, "LSASS.EXE", 999));
        assert!(!is_sensitive_process(4242, "sleep", 999));
        assert!(!is_sensitive_process(4242, "systemd-resolved", 999));
    }

    #[test]
    fn container_argv_builders_validate_and_never_use_a_shell_or_sudo() {
        assert_eq!(
            ContainerListing::Containers.args(),
            ["ps", "-a", "--format", "{{json .}}"]
        );
        assert_eq!(ContainerListing::Volumes.args()[..2], ["volume", "ls"]);
        assert_eq!(
            container_action_args(ContainerAction::Remove, "web-1").expect("rm"),
            ["rm", "-f", "web-1"]
        );
        assert_eq!(
            container_action_args(ContainerAction::ForceStop, "web-1").expect("kill"),
            ["kill", "web-1"]
        );
        assert_eq!(
            image_remove_args("nginx:latest").expect("rmi"),
            ["rmi", "nginx:latest"]
        );
        assert_eq!(
            container_logs_args("web-1", 100, false).expect("logs"),
            ["logs", "--tail", "100", "web-1"]
        );
        assert_eq!(
            container_shell_args("web-1", Some("/bin/zsh")).expect("shell"),
            ["exec", "-it", "web-1", "/bin/zsh"]
        );
        assert_eq!(
            container_shell_args("web-1", None).expect("shell"),
            [
                "exec",
                "-it",
                "web-1",
                "sh",
                "-c",
                DEFAULT_CONTAINER_SHELL_SCRIPT
            ]
        );
        for bad in ["--privileged", "a b", "x;id", ""] {
            assert!(matches!(
                container_action_args(ContainerAction::Start, bad),
                Err(MonitorError::InvalidArgument(_))
            ));
        }
        assert!(matches!(
            container_shell_args("web-1", Some("-c")),
            Err(MonitorError::InvalidArgument(_))
        ));
        // The shell form keeps its exact text after the shared-script refactor.
        assert_eq!(
            container_shell_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                "web-1",
                None
            )
            .expect("shell"),
            "docker exec -it 'web-1' sh -c 'command -v bash >/dev/null 2>&1 && exec bash || exec sh'"
        );
    }

    #[test]
    fn overview_from_separate_listing_outputs_tolerates_missing_side_lists() {
        let overview = container_overview_from_outputs(
            ContainerEngine::Podman,
            ContainerPrivilege::CurrentUser,
            r#"[{"Id":"abc","Names":["web"],"Image":"nginx","State":"running","Status":"Up"}]"#,
            None,
            Some("not json"),
            Some(r#"{"Name":"data","Driver":"local"}"#),
        )
        .expect("overview");
        assert_eq!(overview.engine, ContainerEngine::Podman);
        assert_eq!(overview.containers.len(), 1);
        assert!(overview.images.is_empty());
        assert!(overview.networks.is_empty());
        assert_eq!(overview.volumes.len(), 1);
        assert!(matches!(
            container_overview_from_outputs(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                "{broken",
                None,
                None,
                None
            ),
            Err(MonitorError::CommandFailed { .. })
        ));
    }

    #[test]
    fn docker_desktop_not_running_on_windows_is_a_daemon_problem() {
        let error = classify_container_error(
            ContainerEngine::Docker,
            ContainerPrivilege::CurrentUser,
            "error during connect: Get \"http://%2F%2F.%2Fpipe%2Fdocker_engine/v1.47/containers/json\": \
             open //./pipe/docker_engine: The system cannot find the file specified.",
        );
        assert!(
            matches!(error, MonitorError::DaemonUnavailable { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn resource_probe_parses_cpu_cores_cpu_breakdown_and_memory_cache() {
        let t1 = concat!(
            "---SL:CPUS---\n8\n",
            "---SL:STAT---\ncpu  1000 100 300 8000 200 50 50 0\n",
            "---SL:MEMINFO---\n",
            "MemTotal:       16384000 kB\n",
            "MemAvailable:   10000000 kB\n",
            "Buffers:         1000000 kB\n",
            "Cached:          2000000 kB\n",
            "SReclaimable:     500000 kB\n",
            "---SL:END---\n",
        );
        let t2 = concat!(
            "---SL:CPUS---\n8\n",
            "---SL:STAT---\ncpu  1200 100 400 8600 300 50 50 0\n",
            "---SL:MEMINFO---\n",
            "MemTotal:       16384000 kB\n",
            "MemAvailable:   10000000 kB\n",
            "Buffers:         1000000 kB\n",
            "Cached:          2000000 kB\n",
            "SReclaimable:     500000 kB\n",
            "---SL:END---\n",
        );
        let s1 = parse_resource_sample(t1, 1_000).expect("t1");
        assert_eq!(s1.host.cpu_cores, Some(8));
        assert_eq!(
            s1.memory.and_then(|m| m.cached_bytes),
            Some(3_500_000 * 1024)
        );
        let s2 = parse_resource_sample(t2, 2_000).expect("t2");
        let snap = compute_resource_snapshot(Some(&s1), &s2);
        // Delta total = 200 user + 100 sys + 600 idle + 100 iowait = 1000
        let breakdown = snap.cpu_breakdown.expect("cpu breakdown");
        assert!((breakdown.user_percent - 20.0).abs() < 0.1);
        assert!((breakdown.system_percent - 10.0).abs() < 0.1);
        assert!((breakdown.iowait_percent - 10.0).abs() < 0.1);
    }
}
