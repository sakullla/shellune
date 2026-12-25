//! Transport-agnostic resource, process, and container (Docker/Podman) monitoring
//! domain types, parsers, and command builders (R1, R2).
//!
//! Nothing here opens a connection or spawns a process: the SSH layer runs the probe
//! commands over a non-interactive `exec` channel, and the local terminal layer samples
//! this machine directly, and both translate into these types. Missing or restricted
//! metrics degrade to `None` gaps (never fabricated zeroes) or explicit [`MonitorError`]
//! variants so the UI can explain the reason and stop polling.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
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

/// Maximum output bytes captured by a container live-stats or mount inspect probe (512 KiB).
pub const DEFAULT_CONTAINER_STATS_MAX_BYTES: usize = 512 * 1024;

/// Maximum output bytes captured by a listening ports/connections probe (512 KiB).
pub const DEFAULT_PORTS_MAX_BYTES: usize = 512 * 1024;

/// Maximum output bytes captured by a system services probe (512 KiB).
pub const DEFAULT_SERVICES_MAX_BYTES: usize = 512 * 1024;

/// Maximum output bytes captured by a signal or container action command (64 KiB).
pub const DEFAULT_ACTION_MAX_BYTES: usize = 64 * 1024;

/// Default ring-buffer depth for [`ResourceSampler`] trend history (15 minutes at 1s cadence).
pub const DEFAULT_HISTORY_CAPACITY: usize = 900;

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
    "(grep '^cpu' /proc/stat 2>/dev/null || head -n 1 /proc/stat 2>/dev/null || sed -n '1p' /proc/stat 2>/dev/null) || true; ",
    "printf -- '---SL:MEMINFO---\\n'; ",
    "cat /proc/meminfo 2>/dev/null || true; ",
    "printf -- '---SL:NETDEV---\\n'; ",
    "cat /proc/net/dev 2>/dev/null || true; ",
    "printf -- '---SL:DISKSTATS---\\n'; ",
    "cat /proc/diskstats 2>/dev/null || true; ",
    "printf -- '---SL:DF---\\n'; ",
    "(df -Pk 2>/dev/null || df -k 2>/dev/null) || true; ",
    "printf -- '---SL:END---\\n'"
);

/// Single-shot read-only POSIX/Linux listening ports and network connections probe (R9).
///
/// Tries `ss` (`-tulnp` with `-tuln` fallback), then `netstat` (`-tulnp` / `-tuln`), and
/// finally `lsof` on BSD/macOS hosts, checking each tool's actual exit status before
/// committing to a section marker so failing tools fall through instead of reporting a
/// false-empty result. Emits `---SL:PORTS-ERR---` when installed tools all fail, or
/// `---SL:PORTS-UNSUPPORTED---` when none exist. Never writes to the remote host.
pub const PORTS_PROBE_COMMAND: &str = concat!(
    "FOUND=0; ",
    "if command -v ss >/dev/null 2>&1; then FOUND=1; ",
    "if OUT=$(LC_ALL=C ss -tulnp 2>/dev/null) || OUT=$(LC_ALL=C ss -tuln); then ",
    "printf -- '---SL:PORTS-SS---\\n%s\\n---SL:END---\\n' \"$OUT\"; exit 0; fi; fi; ",
    "if command -v netstat >/dev/null 2>&1; then FOUND=1; ",
    "if OUT=$(LC_ALL=C netstat -tulnp 2>/dev/null) || OUT=$(LC_ALL=C netstat -tuln); then ",
    "printf -- '---SL:PORTS-NETSTAT---\\n%s\\n---SL:END---\\n' \"$OUT\"; exit 0; fi; fi; ",
    "if command -v lsof >/dev/null 2>&1; then FOUND=1; ",
    "if OUT=$(LC_ALL=C lsof -nP -iTCP -sTCP:LISTEN -iUDP); then ",
    "printf -- '---SL:PORTS-LSOF---\\n%s\\n---SL:END---\\n' \"$OUT\"; exit 0; fi; fi; ",
    "if [ \"$FOUND\" -eq 1 ]; then printf -- '---SL:PORTS-ERR---\\n'; ",
    "else printf -- '---SL:PORTS-UNSUPPORTED---\\n'; fi; ",
    "printf -- '---SL:END---\\n'"
);

/// Single-shot read-only POSIX/Linux system services probe (`systemd`) (R9).
///
/// Checks both `systemctl` availability and `/run/systemd/system` (PID 1) so minimal
/// containers and non-systemd hosts degrade cleanly with an explicit reason. Keeps
/// `systemctl` stderr intact so permission or daemon diagnostics can be classified.
pub const SERVICES_PROBE_COMMAND: &str = concat!(
    "if command -v systemctl >/dev/null 2>&1; then ",
    "if [ -d /run/systemd/system ]; then ",
    "printf -- '---SL:SVC-SYSTEMD---\\n'; ",
    "LC_ALL=C systemctl list-units --type=service --all --no-pager --no-legend --plain || printf -- '\\n---SL:SVC-ERR---\\n'; ",
    "else printf -- '---SL:SVC-NO-PID1---\\n'; fi; ",
    "else printf -- '---SL:SVC-UNSUPPORTED---\\n'; fi; ",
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

/// Selectable historical time window for interactive resource trend charts (R8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MonitorTimeWindow {
    /// Last 1 minute (`60_000` ms).
    #[default]
    OneMinute,
    /// Last 5 minutes (`300_000` ms).
    FiveMinutes,
    /// Last 15 minutes (`900_000` ms).
    FifteenMinutes,
}

impl MonitorTimeWindow {
    /// All selectable windows in ascending duration order.
    pub const ALL: [Self; 3] = [Self::OneMinute, Self::FiveMinutes, Self::FifteenMinutes];

    /// Window span in milliseconds.
    #[must_use]
    pub const fn duration_ms(self) -> u64 {
        match self {
            Self::OneMinute => 60_000,
            Self::FiveMinutes => 300_000,
            Self::FifteenMinutes => 900_000,
        }
    }

    /// Window span in seconds.
    #[must_use]
    pub const fn duration_secs(self) -> u64 {
        self.duration_ms() / 1_000
    }

    /// Short display label (`1m`, `5m`, `15m`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OneMinute => "1m",
            Self::FiveMinutes => "5m",
            Self::FifteenMinutes => "15m",
        }
    }
}

/// One timestamped series of optional `f32` values (`(captured_at_ms, value)`).
pub type TrendSeriesF32 = Vec<(u64, Option<f32>)>;

/// One timestamped series of optional `f64` values (`(captured_at_ms, value)`).
pub type TrendSeriesF64 = Vec<(u64, Option<f64>)>;

/// Summary statistics for a trend series over a time window, ignoring `None` gaps (R8).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrendStats<T> {
    /// Most recent non-`None` value in the window.
    pub latest: Option<T>,
    /// Maximum non-`None` value in the window.
    pub peak: Option<T>,
    /// Arithmetic mean of non-`None` values in the window.
    pub average: Option<T>,
    /// Number of non-`None` samples included in the statistics.
    pub sample_count: usize,
}

/// Computes `latest / peak / average` for an `f32` timestamped series while ignoring `None` gaps.
#[must_use]
pub fn compute_trend_stats_f32(points: &[(u64, Option<f32>)]) -> TrendStats<f32> {
    let mut latest = None;
    let mut peak: Option<f32> = None;
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for &(_, value) in points {
        let Some(v) = value.filter(|v| v.is_finite()) else {
            continue;
        };
        latest = Some(v);
        peak = Some(peak.map_or(v, |cur| cur.max(v)));
        sum += f64::from(v);
        count += 1;
    }
    let average = (count > 0).then(|| (sum / count as f64) as f32);
    TrendStats {
        latest,
        peak,
        average,
        sample_count: count,
    }
}

/// Computes `latest / peak / average` for an `f64` timestamped series while ignoring `None` gaps.
#[must_use]
pub fn compute_trend_stats_f64(points: &[(u64, Option<f64>)]) -> TrendStats<f64> {
    let mut latest = None;
    let mut peak: Option<f64> = None;
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for &(_, value) in points {
        let Some(v) = value.filter(|v| v.is_finite()) else {
            continue;
        };
        latest = Some(v);
        peak = Some(peak.map_or(v, |cur| cur.max(v)));
        sum += v;
        count += 1;
    }
    let average = (count > 0).then(|| sum / count as f64);
    TrendStats {
        latest,
        peak,
        average,
        sample_count: count,
    }
}

/// Isolated availability status of one optional monitoring sub-module (R9).
///
/// Missing OS tools, restricted permissions, or transient command errors degrade only the
/// owning module while leaving the rest of the monitor functional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonitorModuleStatus<T> {
    /// The module has not been probed yet.
    #[default]
    NotProbed,
    /// The module returned usable data.
    Available(T),
    /// The host does not expose this capability or the current user lacks permission.
    Unavailable {
        /// Human-readable explanation suitable for inline degraded UI state.
        reason: String,
    },
    /// The probe failed transiently (timeout, unexpected non-zero exit, malformed output).
    Error {
        /// Sanitized diagnostic detail.
        detail: String,
    },
}

impl<T> MonitorModuleStatus<T> {
    /// Wraps `data` as [`Self::Available`].
    #[must_use]
    pub const fn available(data: T) -> Self {
        Self::Available(data)
    }

    /// Creates an [`Self::Unavailable`] status with a human-readable reason.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    /// Creates an [`Self::Error`] status with sanitized diagnostic detail.
    #[must_use]
    pub fn error(detail: impl Into<String>) -> Self {
        Self::Error {
            detail: detail.into(),
        }
    }

    /// Borrows the inner value, preserving the status variant.
    #[must_use]
    pub fn as_ref(&self) -> MonitorModuleStatus<&T> {
        match self {
            Self::NotProbed => MonitorModuleStatus::NotProbed,
            Self::Available(value) => MonitorModuleStatus::Available(value),
            Self::Unavailable { reason } => MonitorModuleStatus::Unavailable {
                reason: reason.clone(),
            },
            Self::Error { detail } => MonitorModuleStatus::Error {
                detail: detail.clone(),
            },
        }
    }

    /// Returns the inner value when [`Self::Available`].
    #[must_use]
    pub const fn data(&self) -> Option<&T> {
        match self {
            Self::Available(value) => Some(value),
            _ => None,
        }
    }

    /// Whether the module has available data.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available(_))
    }

    /// Whether the module is explicitly unavailable on this host.
    #[must_use]
    pub const fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }

    /// Diagnostic reason for [`Self::Unavailable`] or [`Self::Error`], if any.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unavailable { reason } => Some(reason.as_str()),
            Self::Error { detail } => Some(detail.as_str()),
            _ => None,
        }
    }

    /// Transforms an available payload while preserving all other variants.
    #[must_use]
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> MonitorModuleStatus<U> {
        match self {
            Self::NotProbed => MonitorModuleStatus::NotProbed,
            Self::Available(value) => MonitorModuleStatus::Available(f(value)),
            Self::Unavailable { reason } => MonitorModuleStatus::Unavailable { reason },
            Self::Error { detail } => MonitorModuleStatus::Error { detail },
        }
    }

    /// Converts a [`MonitorError`] into an isolated [`Self::Unavailable`] or [`Self::Error`].
    #[must_use]
    pub fn from_monitor_error(error: &MonitorError) -> Self {
        match error {
            MonitorError::Unsupported(reason) => Self::unavailable(reason.clone()),
            MonitorError::EngineNotFound { .. }
            | MonitorError::PermissionDenied { .. }
            | MonitorError::DaemonUnavailable { .. } => Self::unavailable(error.to_string()),
            MonitorError::Exec(_)
            | MonitorError::CommandFailed { .. }
            | MonitorError::InvalidArgument(_) => Self::error(error.to_string()),
        }
    }
}

/// Cumulative CPU jiffy counters for a single logical core (`cpu0`, `cpu1`, ...) (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuCoreCounter {
    /// Zero-based logical core index.
    pub core_index: u32,
    /// Core label (e.g. `"cpu0"`).
    pub label: String,
    /// Cumulative jiffy counter.
    pub counter: CpuCounter,
}

/// Computed per-core CPU utilization snapshot (R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CpuCoreUsage {
    /// Zero-based logical core index.
    pub core_index: u32,
    /// Core label (e.g. `"cpu0"`).
    pub label: String,
    /// Core CPU utilization percentage (`0.0..=100.0`), `None` on first sample or after a gap.
    pub usage_percent: Option<f32>,
    /// User-space CPU percentage when `/proc/stat` breakdown is available.
    pub user_percent: Option<f32>,
    /// Kernel-space CPU percentage when `/proc/stat` breakdown is available.
    pub system_percent: Option<f32>,
    /// I/O wait CPU percentage when `/proc/stat` breakdown is available.
    pub iowait_percent: Option<f32>,
}

/// Cumulative block-device I/O counters from `/proc/diskstats` (512-byte sectors) (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskIoCounter {
    /// Block device name (e.g. `"sda"`, `"nvme0n1"`, `"vda"`).
    pub device: String,
    /// Cumulative bytes read (`sectors_read * 512`).
    pub read_bytes: u64,
    /// Cumulative bytes written (`sectors_written * 512`).
    pub write_bytes: u64,
    /// Cumulative milliseconds spent doing I/O, when reported.
    pub io_time_ms: Option<u64>,
    /// Number of I/Os currently in progress, when reported.
    pub in_progress: Option<u64>,
}

/// Block-device I/O throughput computed between consecutive samples (R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiskIoRate {
    /// Block device name (e.g. `"sda"`, `"nvme0n1"`, `"vda"`, or `"system"` on aggregate fallbacks).
    pub device: String,
    /// Cumulative bytes read.
    pub read_bytes_total: u64,
    /// Cumulative bytes written.
    pub write_bytes_total: u64,
    /// Read throughput in bytes/sec (`None` on first sample, gap, or counter reset).
    pub read_bytes_per_sec: Option<f64>,
    /// Write throughput in bytes/sec (`None` on first sample, gap, or counter reset).
    pub write_bytes_per_sec: Option<f64>,
    /// Percentage of the sampling interval spent doing I/O (`0.0..=100.0`), when available.
    pub busy_percent: Option<f32>,
    /// Whether this device observed active I/O in this sample.
    pub active: bool,
}

/// Extended raw resource sample pairing [`RawResourceSample`] with isolated per-core CPU
/// and block-device disk I/O counters (R9).
#[derive(Clone, Debug, PartialEq)]
pub struct ExtendedResourceSample {
    /// Core resource sample (host info, aggregate CPU, memory, swap, mounts, network).
    pub base: RawResourceSample,
    /// Per-core CPU counters (`cpu0..cpuN`), isolated so absence never fails aggregate metrics.
    pub cpu_cores: MonitorModuleStatus<Vec<CpuCoreCounter>>,
    /// Block-device disk I/O counters (`/proc/diskstats`), isolated per module.
    pub disk_io: MonitorModuleStatus<Vec<DiskIoCounter>>,
}

/// Extended computed resource snapshot pairing [`ResourceSnapshot`] with isolated per-core
/// CPU utilization and block-device disk I/O throughput rates (R9).
#[derive(Clone, Debug, PartialEq)]
pub struct ExtendedResourceSnapshot {
    /// Core computed resource snapshot.
    pub base: ResourceSnapshot,
    /// Per-core CPU utilization percentages.
    pub cpu_cores: MonitorModuleStatus<Vec<CpuCoreUsage>>,
    /// Per-device block I/O read/write throughput rates.
    pub disk_io: MonitorModuleStatus<Vec<DiskIoRate>>,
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
    /// Block-device disk I/O rates `(device_name, read_bytes_per_sec, write_bytes_per_sec)`.
    pub disk_io_rates: Vec<(String, Option<f64>, Option<f64>)>,
    /// Network rates `(interface_name, rx_bytes_per_sec, tx_bytes_per_sec)`.
    pub net_rates: Vec<(String, Option<f64>, Option<f64>)>,
}

/// Stateful resource sampler computing CPU/disk-I/O/network deltas and retaining bounded trend history.
#[derive(Clone, Debug)]
pub struct ResourceSampler {
    previous: Option<RawResourceSample>,
    previous_cpu_cores: Option<Vec<CpuCoreCounter>>,
    previous_disk_io: Option<(u64, Vec<DiskIoCounter>)>,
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
            previous_cpu_cores: None,
            previous_disk_io: None,
            history: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Maximum number of trend points retained in the ring buffer.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Incorporates a new raw sample, updates deltas against the previous sample, pushes a
    /// trend point, and returns the computed [`ResourceSnapshot`].
    pub fn record_sample(&mut self, sample: RawResourceSample) -> ResourceSnapshot {
        let snapshot = compute_resource_snapshot(self.previous.as_ref(), &sample);
        self.push_point(trend_point(&snapshot, None));
        self.previous = Some(sample);
        self.previous_cpu_cores = None;
        self.previous_disk_io = None;
        snapshot
    }

    /// Incorporates an [`ExtendedResourceSample`], computing aggregate, per-core CPU,
    /// block-device disk I/O, and network deltas while pushing one trend point.
    pub fn record_extended_sample(
        &mut self,
        sample: ExtendedResourceSample,
    ) -> ExtendedResourceSnapshot {
        let captured_at_ms = sample.base.captured_at_ms;
        let snapshot = compute_extended_resource_snapshot(
            self.previous.as_ref(),
            self.previous_cpu_cores.as_deref(),
            self.previous_disk_io
                .as_ref()
                .map(|(ts, counters)| (*ts, counters.as_slice())),
            &sample,
        );
        self.push_point(trend_point(&snapshot.base, snapshot.disk_io.data()));
        self.previous = Some(sample.base);
        self.previous_cpu_cores = sample.cpu_cores.data().cloned();
        self.previous_disk_io = sample
            .disk_io
            .data()
            .cloned()
            .map(|counters| (captured_at_ms, counters));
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
        self.clear_baselines();
        self.push_point(trend_point(snapshot, None));
    }

    /// Records an [`ExtendedResourceSnapshot`] whose deltas were already computed by its
    /// source (for example [`LocalMonitor::sample_resources_extended`]).
    pub fn record_extended_snapshot(&mut self, snapshot: &ExtendedResourceSnapshot) {
        self.clear_baselines();
        self.push_point(trend_point(&snapshot.base, snapshot.disk_io.data()));
    }

    /// Records a missing-sample gap in the trend history and clears all delta baselines so
    /// the next recovered sample does not compute an artificial average across the outage.
    pub fn record_gap(&mut self, captured_at_ms: u64) {
        self.clear_baselines();
        self.push_point(ResourceTrendPoint {
            captured_at_ms,
            cpu_percent: None,
            memory_percent: None,
            swap_percent: None,
            disk_percents: Vec::new(),
            disk_io_rates: Vec::new(),
            net_rates: Vec::new(),
        });
    }

    /// Recorded trend points ordered oldest to newest.
    #[must_use]
    pub fn history(&self) -> &VecDeque<ResourceTrendPoint> {
        &self.history
    }

    /// Trend points falling within `window` ending at the newest recorded timestamp,
    /// preserving `captured_at_ms` and all `None` gap markers.
    #[must_use]
    pub fn window_points(&self, window: MonitorTimeWindow) -> Vec<&ResourceTrendPoint> {
        let Some(latest_ms) = self.history.back().map(|p| p.captured_at_ms) else {
            return Vec::new();
        };
        self.window_points_at(window, latest_ms)
    }

    /// Trend points falling within `[now_ms - window.duration_ms(), now_ms]`, preserving
    /// chronological order, timestamps, and `None` gap markers.
    #[must_use]
    pub fn window_points_at(
        &self,
        window: MonitorTimeWindow,
        now_ms: u64,
    ) -> Vec<&ResourceTrendPoint> {
        let cutoff = now_ms.saturating_sub(window.duration_ms());
        self.history
            .iter()
            .filter(|point| point.captured_at_ms >= cutoff && point.captured_at_ms <= now_ms)
            .collect()
    }

    /// Timestamped aggregate CPU percentage series for `window` (`None` = gap).
    #[must_use]
    pub fn cpu_series(&self, window: MonitorTimeWindow) -> TrendSeriesF32 {
        self.window_points(window)
            .into_iter()
            .map(|p| (p.captured_at_ms, p.cpu_percent))
            .collect()
    }

    /// Timestamped memory usage percentage series for `window` (`None` = gap).
    #[must_use]
    pub fn memory_series(&self, window: MonitorTimeWindow) -> TrendSeriesF32 {
        self.window_points(window)
            .into_iter()
            .map(|p| (p.captured_at_ms, p.memory_percent))
            .collect()
    }

    /// Timestamped swap usage percentage series for `window` (`None` = gap).
    #[must_use]
    pub fn swap_series(&self, window: MonitorTimeWindow) -> TrendSeriesF32 {
        self.window_points(window)
            .into_iter()
            .map(|p| (p.captured_at_ms, p.swap_percent))
            .collect()
    }

    /// Timestamped disk capacity usage percentage series for `mount_point` over `window`.
    #[must_use]
    pub fn disk_usage_series(
        &self,
        mount_point: &str,
        window: MonitorTimeWindow,
    ) -> TrendSeriesF32 {
        self.window_points(window)
            .into_iter()
            .map(|p| {
                let value = p
                    .disk_percents
                    .iter()
                    .find(|(m, _)| m == mount_point)
                    .map(|(_, pct)| *pct);
                (p.captured_at_ms, value)
            })
            .collect()
    }

    /// Timestamped block-device disk I/O `(read_B/s, write_B/s)` series for `device` over `window`.
    #[must_use]
    pub fn disk_io_series(
        &self,
        device: &str,
        window: MonitorTimeWindow,
    ) -> (TrendSeriesF64, TrendSeriesF64) {
        let points = self.window_points(window);
        let mut read = Vec::with_capacity(points.len());
        let mut write = Vec::with_capacity(points.len());
        for p in points {
            if let Some((_, r, w)) = p.disk_io_rates.iter().find(|(dev, _, _)| dev == device) {
                read.push((p.captured_at_ms, *r));
                write.push((p.captured_at_ms, *w));
            } else {
                read.push((p.captured_at_ms, None));
                write.push((p.captured_at_ms, None));
            }
        }
        (read, write)
    }

    /// Timestamped network `(rx_B/s, tx_B/s)` series for `iface` over `window`.
    #[must_use]
    pub fn net_series(
        &self,
        iface: &str,
        window: MonitorTimeWindow,
    ) -> (TrendSeriesF64, TrendSeriesF64) {
        let points = self.window_points(window);
        let mut rx = Vec::with_capacity(points.len());
        let mut tx = Vec::with_capacity(points.len());
        for p in points {
            if let Some((_, r, t)) = p.net_rates.iter().find(|(name, _, _)| name == iface) {
                rx.push((p.captured_at_ms, *r));
                tx.push((p.captured_at_ms, *t));
            } else {
                rx.push((p.captured_at_ms, None));
                tx.push((p.captured_at_ms, None));
            }
        }
        (rx, tx)
    }

    /// Clears all delta baselines and trend history.
    pub fn reset(&mut self) {
        self.clear_baselines();
        self.history.clear();
    }

    fn clear_baselines(&mut self) {
        self.previous = None;
        self.previous_cpu_cores = None;
        self.previous_disk_io = None;
    }

    fn push_point(&mut self, point: ResourceTrendPoint) {
        while self.history.len() >= self.capacity {
            self.history.pop_front();
        }
        self.history.push_back(point);
    }
}

fn trend_point(
    snapshot: &ResourceSnapshot,
    disk_io: Option<&Vec<DiskIoRate>>,
) -> ResourceTrendPoint {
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
        disk_io_rates: disk_io
            .map(|rates| {
                rates
                    .iter()
                    .map(|d| {
                        (
                            d.device.clone(),
                            d.read_bytes_per_sec,
                            d.write_bytes_per_sec,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        net_rates: snapshot
            .net
            .iter()
            .map(|n| (n.name.clone(), n.rx_bytes_per_sec, n.tx_bytes_per_sec))
            .collect(),
    }
}

/// Computes per-core CPU utilization deltas from consecutive [`CpuCoreCounter`] slices.
///
/// On the first sample (`previous == None`) or after a gap, every core reports
/// `usage_percent: None` rather than fabricating zero.
#[must_use]
pub fn compute_cpu_core_usages(
    previous: Option<&[CpuCoreCounter]>,
    current: &MonitorModuleStatus<Vec<CpuCoreCounter>>,
) -> MonitorModuleStatus<Vec<CpuCoreUsage>> {
    match current {
        MonitorModuleStatus::NotProbed => MonitorModuleStatus::NotProbed,
        MonitorModuleStatus::Unavailable { reason } => MonitorModuleStatus::Unavailable {
            reason: reason.clone(),
        },
        MonitorModuleStatus::Error { detail } => MonitorModuleStatus::Error {
            detail: detail.clone(),
        },
        MonitorModuleStatus::Available(curr_cores) => {
            let prev_by_idx: HashMap<u32, CpuCounter> = previous
                .map(|cores| cores.iter().map(|c| (c.core_index, c.counter)).collect())
                .unwrap_or_default();
            let usages = curr_cores
                .iter()
                .map(|curr| {
                    let (usage_percent, breakdown) = match prev_by_idx.get(&curr.core_index) {
                        Some(&prev) => (
                            compute_cpu_percent(prev, curr.counter),
                            compute_cpu_breakdown(prev, curr.counter),
                        ),
                        None => (None, None),
                    };
                    CpuCoreUsage {
                        core_index: curr.core_index,
                        label: curr.label.clone(),
                        usage_percent,
                        user_percent: breakdown.map(|b| b.user_percent),
                        system_percent: breakdown.map(|b| b.system_percent),
                        iowait_percent: breakdown.map(|b| b.iowait_percent),
                    }
                })
                .collect();
            MonitorModuleStatus::Available(usages)
        }
    }
}

/// Computes block-device disk I/O throughput rates from consecutive [`DiskIoCounter`] slices.
///
/// Counter wraps/resets, missing baselines, and zero elapsed intervals yield `None` rates
/// rather than fabricated zeroes or negative spikes.
#[must_use]
pub fn compute_disk_io_rates(
    previous: Option<(u64, &[DiskIoCounter])>,
    current_captured_at_ms: u64,
    current: &MonitorModuleStatus<Vec<DiskIoCounter>>,
) -> MonitorModuleStatus<Vec<DiskIoRate>> {
    match current {
        MonitorModuleStatus::NotProbed => MonitorModuleStatus::NotProbed,
        MonitorModuleStatus::Unavailable { reason } => MonitorModuleStatus::Unavailable {
            reason: reason.clone(),
        },
        MonitorModuleStatus::Error { detail } => MonitorModuleStatus::Error {
            detail: detail.clone(),
        },
        MonitorModuleStatus::Available(curr_disks) => {
            let elapsed_ms = previous.and_then(|(prev_ts, _)| {
                let delta = current_captured_at_ms.checked_sub(prev_ts)?;
                (delta > 0).then_some(delta)
            });
            let elapsed_secs = elapsed_ms.map(|ms| ms as f64 / 1_000.0);
            let prev_by_dev: HashMap<&str, &DiskIoCounter> = previous
                .map(|(_, disks)| disks.iter().map(|d| (d.device.as_str(), d)).collect())
                .unwrap_or_default();

            let rates = curr_disks
                .iter()
                .map(|curr| {
                    let (read_bytes_per_sec, write_bytes_per_sec, busy_percent) = match (
                        elapsed_secs,
                        elapsed_ms,
                        prev_by_dev.get(curr.device.as_str()),
                    ) {
                        (Some(secs), Some(ms), Some(prev)) => {
                            let read = curr
                                .read_bytes
                                .checked_sub(prev.read_bytes)
                                .map(|delta| delta as f64 / secs);
                            let write = curr
                                .write_bytes
                                .checked_sub(prev.write_bytes)
                                .map(|delta| delta as f64 / secs);
                            let busy = match (prev.io_time_ms, curr.io_time_ms) {
                                (Some(p_io), Some(c_io)) => c_io.checked_sub(p_io).map(|d| {
                                    ((d as f64 / ms as f64) * 100.0).clamp(0.0, 100.0) as f32
                                }),
                                _ => None,
                            };
                            (read, write, busy)
                        }
                        _ => (None, None, None),
                    };
                    let active = curr.in_progress.is_some_and(|n| n > 0)
                        || read_bytes_per_sec.is_some_and(|v| v > 0.0)
                        || write_bytes_per_sec.is_some_and(|v| v > 0.0)
                        || busy_percent.is_some_and(|v| v > 0.0);
                    DiskIoRate {
                        device: curr.device.clone(),
                        read_bytes_total: curr.read_bytes,
                        write_bytes_total: curr.write_bytes,
                        read_bytes_per_sec,
                        write_bytes_per_sec,
                        busy_percent,
                        active,
                    }
                })
                .collect();
            MonitorModuleStatus::Available(rates)
        }
    }
}

/// Computes an [`ExtendedResourceSnapshot`] from optional previous baselines and `current`.
#[must_use]
pub fn compute_extended_resource_snapshot(
    previous_base: Option<&RawResourceSample>,
    previous_cpu_cores: Option<&[CpuCoreCounter]>,
    previous_disk_io: Option<(u64, &[DiskIoCounter])>,
    current: &ExtendedResourceSample,
) -> ExtendedResourceSnapshot {
    let base = compute_resource_snapshot(previous_base, &current.base);
    let cpu_cores = compute_cpu_core_usages(previous_cpu_cores, &current.cpu_cores);
    let disk_io = compute_disk_io_rates(
        previous_disk_io,
        current.base.captured_at_ms,
        &current.disk_io,
    );
    ExtendedResourceSnapshot {
        base,
        cpu_cores,
        disk_io,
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

/// Parses output produced by [`RESOURCE_PROBE_COMMAND`] into an [`ExtendedResourceSample`],
/// including per-core `/proc/stat` counters and `/proc/diskstats` block-device I/O counters
/// with per-module [`MonitorModuleStatus`] isolation (R9).
///
/// # Errors
///
/// Returns [`MonitorError::Unsupported`] when the output lacks probe markers or contains
/// no usable host/resource metrics.
pub fn parse_extended_resource_sample(
    output: &str,
    captured_at_ms: u64,
) -> Result<ExtendedResourceSample, MonitorError> {
    let base = parse_resource_sample(output, captured_at_ms)?;
    let sections = split_sections(output);

    let parsed_cores = sections
        .get("STAT")
        .map(|s| parse_proc_stat_cores(s))
        .unwrap_or_default();
    let cpu_cores = if parsed_cores.is_empty() {
        MonitorModuleStatus::unavailable(
            "per-core CPU counters (/proc/stat cpuN) are unavailable on this host",
        )
    } else {
        MonitorModuleStatus::Available(parsed_cores)
    };

    let parsed_disk_io = sections
        .get("DISKSTATS")
        .map(|s| parse_proc_diskstats(s))
        .unwrap_or_default();
    let disk_io = if parsed_disk_io.is_empty() {
        MonitorModuleStatus::unavailable(
            "block-device disk I/O counters (/proc/diskstats) are unavailable on this host",
        )
    } else {
        MonitorModuleStatus::Available(parsed_disk_io)
    };

    Ok(ExtendedResourceSample {
        base,
        cpu_cores,
        disk_io,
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
    parse_proc_stat_cpu_fields(line)
}

fn parse_proc_stat_cpu_fields(line: &str) -> Option<CpuCounter> {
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

/// Parses per-core `cpu0`, `cpu1`, ... lines from Linux `/proc/stat` (R9).
#[must_use]
pub fn parse_proc_stat_cores(text: &str) -> Vec<CpuCoreCounter> {
    let mut cores = Vec::new();
    let mut seen = HashSet::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some(token) = line.split_whitespace().next() else {
            continue;
        };
        let Some(idx_str) = token.strip_prefix("cpu") else {
            continue;
        };
        if idx_str.is_empty() || !idx_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(core_index) = idx_str.parse::<u32>() else {
            continue;
        };
        let Some(counter) = parse_proc_stat_cpu_fields(line) else {
            continue;
        };
        if seen.insert(core_index) {
            cores.push(CpuCoreCounter {
                core_index,
                label: token.to_owned(),
                counter,
            });
        }
    }
    cores.sort_by_key(|c| c.core_index);
    cores
}

/// Parses Linux `/proc/diskstats` into whole-device block I/O counters (R9).
///
/// Skips virtual loop/RAM/optical devices and omits partitions whose parent whole block
/// device is present in the same snapshot to prevent double-counting.
#[must_use]
pub fn parse_proc_diskstats(text: &str) -> Vec<DiskIoCounter> {
    let mut raw_entries = Vec::new();
    for raw_line in text.lines() {
        let fields: Vec<&str> = raw_line.split_whitespace().collect();
        // Standard `/proc/diskstats` has at least 14 columns (major, minor, name, 11 stats).
        if fields.len() < 14 {
            continue;
        }
        if fields[0].parse::<u32>().is_err() || fields[1].parse::<u32>().is_err() {
            continue;
        }
        let device = fields[2];
        if is_ignored_block_device(device) {
            continue;
        }
        let Ok(sectors_read) = fields[5].parse::<u64>() else {
            continue;
        };
        let Ok(sectors_written) = fields[9].parse::<u64>() else {
            continue;
        };
        let in_progress = fields[11].parse::<u64>().ok();
        let io_time_ms = fields[12].parse::<u64>().ok();
        raw_entries.push(DiskIoCounter {
            device: device.to_owned(),
            read_bytes: sectors_read.saturating_mul(512),
            write_bytes: sectors_written.saturating_mul(512),
            io_time_ms,
            in_progress,
        });
    }

    let present: HashSet<String> = raw_entries.iter().map(|e| e.device.clone()).collect();
    let mut seen = HashSet::new();
    let mut out: Vec<DiskIoCounter> = raw_entries
        .into_iter()
        .filter(|entry| {
            if let Some(parent) = block_partition_parent(&entry.device)
                && present.contains(parent)
            {
                return false;
            }
            seen.insert(entry.device.clone())
        })
        .collect();
    out.sort_by(|a, b| a.device.cmp(&b.device));
    out
}

fn is_ignored_block_device(name: &str) -> bool {
    const PREFIXES: [&str; 5] = ["loop", "ram", "zram", "fd", "sr"];
    PREFIXES.iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn block_partition_parent(device: &str) -> Option<&str> {
    // e.g. `nvme0n1p1` -> `nvme0n1`, `mmcblk0p2` -> `mmcblk0`
    if let Some(pos) = device.rfind('p')
        && pos > 0
        && device.as_bytes()[pos - 1].is_ascii_digit()
        && pos + 1 < device.len()
        && device[pos + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        return Some(&device[..pos]);
    }
    // e.g. `sda1` -> `sda`, `vda15` -> `vda`, `xvda1` -> `xvda`, `hda2` -> `hda`
    for prefix in ["sd", "vd", "xvd", "hd", "dasd"] {
        if let Some(rest) = device.strip_prefix(prefix) {
            let letter_len = rest.bytes().take_while(|b| b.is_ascii_lowercase()).count();
            if letter_len > 0
                && letter_len < rest.len()
                && rest[letter_len..].bytes().all(|b| b.is_ascii_digit())
            {
                return Some(&device[..prefix.len() + letter_len]);
            }
        }
    }
    None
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

// ---------------------------------------------------------------------------
// Process Tree Builder (R9)
// ---------------------------------------------------------------------------

/// One flattened row of a parent-child process tree built from [`ProcessEntry`] items (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessTreeRow {
    /// Process identifier.
    pub pid: u32,
    /// Parent process identifier present in the visible tree (`None` for root rows).
    pub tree_parent_pid: Option<u32>,
    /// Nesting depth (`0` for root rows).
    pub depth: usize,
    /// Whether this node has one or more children in the visible tree.
    pub has_children: bool,
    /// Whether this node directly matched the active filter (vs retained only as an ancestor).
    pub is_direct_match: bool,
    /// Index into the source `&[ProcessEntry]` slice.
    pub entry_index: usize,
}

/// Builds a flattened, cycle-safe parent-child process tree from `entries` (R9).
///
/// Preserves the caller's sibling ordering from `entries`. When `matched_pids` is `Some`,
/// retains every matched PID together with all of its ancestor processes up to the root so
/// filtered tree views keep full hierarchy context.
#[must_use]
pub fn build_process_tree(
    entries: &[ProcessEntry],
    matched_pids: Option<&HashSet<u32>>,
) -> Vec<ProcessTreeRow> {
    if entries.is_empty() {
        return Vec::new();
    }

    let mut pid_to_idx: HashMap<u32, usize> = HashMap::with_capacity(entries.len());
    for (idx, entry) in entries.iter().enumerate() {
        pid_to_idx.entry(entry.pid).or_insert(idx);
    }

    let visible: HashSet<u32> = match matched_pids {
        None => pid_to_idx.keys().copied().collect(),
        Some(matched) => {
            let mut keep = HashSet::new();
            for &pid in matched {
                let mut cursor = Some(pid);
                let mut seen_chain = HashSet::new();
                while let Some(cur) = cursor {
                    if !seen_chain.insert(cur) {
                        break;
                    }
                    let Some(&idx) = pid_to_idx.get(&cur) else {
                        break;
                    };
                    keep.insert(cur);
                    cursor = entries[idx].ppid.filter(|&p| p != cur && p != 0);
                }
            }
            keep
        }
    };

    if visible.is_empty() {
        return Vec::new();
    }

    let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut seen_entry_pids = HashSet::new();

    for (idx, entry) in entries.iter().enumerate() {
        if !visible.contains(&entry.pid) || !seen_entry_pids.insert(entry.pid) {
            continue;
        }
        let parent = entry
            .ppid
            .filter(|&ppid| ppid != entry.pid && ppid != 0 && visible.contains(&ppid));
        if let Some(ppid) = parent {
            children.entry(ppid).or_default().push(idx);
        } else {
            roots.push(idx);
        }
    }

    let mut rows = Vec::with_capacity(visible.len());
    let mut visited = HashSet::with_capacity(visible.len());

    #[allow(clippy::too_many_arguments)]
    fn walk(
        idx: usize,
        tree_parent_pid: Option<u32>,
        depth: usize,
        entries: &[ProcessEntry],
        children: &HashMap<u32, Vec<usize>>,
        matched_pids: Option<&HashSet<u32>>,
        visited: &mut HashSet<u32>,
        rows: &mut Vec<ProcessTreeRow>,
    ) {
        let pid = entries[idx].pid;
        if !visited.insert(pid) {
            return;
        }
        let child_indices = children.get(&pid).map(Vec::as_slice).unwrap_or(&[]);
        let has_children = child_indices
            .iter()
            .any(|&child_idx| !visited.contains(&entries[child_idx].pid));
        let is_direct_match = matched_pids.is_none_or(|set| set.contains(&pid));
        rows.push(ProcessTreeRow {
            pid,
            tree_parent_pid,
            depth,
            has_children,
            is_direct_match,
            entry_index: idx,
        });
        for &child_idx in child_indices {
            walk(
                child_idx,
                Some(pid),
                depth + 1,
                entries,
                children,
                matched_pids,
                visited,
                rows,
            );
        }
    }

    for root_idx in roots {
        walk(
            root_idx,
            None,
            0,
            entries,
            &children,
            matched_pids,
            &mut visited,
            &mut rows,
        );
    }

    // Defensive fallback for cyclic ppid graphs with no natural root.
    for (idx, entry) in entries.iter().enumerate() {
        if visible.contains(&entry.pid) && !visited.contains(&entry.pid) {
            walk(
                idx,
                None,
                0,
                entries,
                &children,
                matched_pids,
                &mut visited,
                &mut rows,
            );
        }
    }

    rows
}

// ---------------------------------------------------------------------------
// Listening Ports & Network Connections (R9, R10)
// ---------------------------------------------------------------------------

/// Transport protocol for a network socket entry (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SocketProtocol {
    /// IPv4 TCP socket.
    Tcp,
    /// IPv6 TCP socket.
    Tcp6,
    /// IPv4 UDP socket.
    Udp,
    /// IPv6 UDP socket.
    Udp6,
}

impl SocketProtocol {
    /// Short lowercase protocol label (`tcp`, `tcp6`, `udp`, `udp6`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Tcp6 => "tcp6",
            Self::Udp => "udp",
            Self::Udp6 => "udp6",
        }
    }

    /// Whether this socket uses TCP.
    #[must_use]
    pub const fn is_tcp(self) -> bool {
        matches!(self, Self::Tcp | Self::Tcp6)
    }

    /// Whether this socket uses IPv6.
    #[must_use]
    pub const fn is_ipv6(self) -> bool {
        matches!(self, Self::Tcp6 | Self::Udp6)
    }
}

/// One listening port or network socket entry (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPortEntry {
    /// Transport protocol (`tcp`, `tcp6`, `udp`, `udp6`).
    pub protocol: SocketProtocol,
    /// Normalized local bind address (e.g. `"0.0.0.0"`, `"127.0.0.1"`, `"::"`, `"::1"`).
    pub local_address: String,
    /// Local port number.
    pub local_port: u16,
    /// Peer address when connected, `None` for listening/unconnected sockets.
    pub peer_address: Option<String>,
    /// Peer port when connected.
    pub peer_port: Option<u16>,
    /// Normalized socket state (e.g. `"LISTEN"`, `"UNCONN"`, `"ESTAB"`).
    pub state: String,
    /// Owning process PID, when permissions allow resolving it.
    pub pid: Option<u32>,
    /// Owning process name, when permissions allow resolving it.
    pub process_name: Option<String>,
}

impl NetworkPortEntry {
    /// Whether this socket is listening / bound for incoming traffic.
    #[must_use]
    pub fn is_listening(&self) -> bool {
        let upper = self.state.to_ascii_uppercase();
        upper == "LISTEN"
            || upper == "LISTENING"
            || upper == "UNCONN"
            || (!self.protocol.is_tcp() && upper.is_empty())
    }

    /// Suggested remote target host when creating an SSH local port forward to this port (R10).
    ///
    /// Wildcard binds (`0.0.0.0`, `*`, `::`) map to `"127.0.0.1"`; explicit addresses are preserved.
    #[must_use]
    pub fn forward_target_host(&self) -> &str {
        match self.local_address.as_str() {
            "" | "*" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1",
            other => other,
        }
    }
}

/// Parses output produced by [`PORTS_PROBE_COMMAND`] into an isolated [`MonitorModuleStatus`].
#[must_use]
pub fn parse_ports_probe_output(output: &str) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    parse_ports_probe_output_with_stderr(output, "")
}

/// Parses stdout and stderr produced by [`PORTS_PROBE_COMMAND`] into an isolated
/// [`MonitorModuleStatus`].
#[must_use]
pub fn parse_ports_probe_output_with_stderr(
    stdout: &str,
    stderr: &str,
) -> MonitorModuleStatus<Vec<NetworkPortEntry>> {
    let sections = split_sections(stdout);
    if sections.is_empty() {
        return MonitorModuleStatus::unavailable(
            "remote host did not return listening-port probe markers",
        );
    }
    if sections.contains_key("PORTS-UNSUPPORTED") {
        return MonitorModuleStatus::unavailable(
            "neither ss, netstat, nor lsof is available on this host",
        );
    }
    if sections.contains_key("PORTS-ERR") {
        let diag =
            sanitize_diagnostic(stderr, sections.get("PORTS-ERR").map_or("", String::as_str));
        let lower = diag.to_ascii_lowercase();
        if lower.contains("permission denied")
            || lower.contains("access denied")
            || lower.contains("operation not permitted")
        {
            return MonitorModuleStatus::unavailable(diag);
        }
        return MonitorModuleStatus::error(if diag.is_empty() {
            "all available network port tools (ss/netstat/lsof) failed on this host".to_owned()
        } else {
            diag
        });
    }
    if let Some(ss) = sections.get("PORTS-SS") {
        return MonitorModuleStatus::Available(parse_ss_ports(ss));
    }
    if let Some(netstat) = sections.get("PORTS-NETSTAT") {
        return MonitorModuleStatus::Available(parse_netstat_ports(netstat));
    }
    if let Some(lsof) = sections.get("PORTS-LSOF") {
        return MonitorModuleStatus::Available(parse_lsof_ports(lsof));
    }
    MonitorModuleStatus::unavailable("no supported network port listing section was returned")
}

/// Parses Linux `ss -tulnp` / `ss -tuln` stdout into structured [`NetworkPortEntry`] rows.
#[must_use]
pub fn parse_ss_ports(text: &str) -> Vec<NetworkPortEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("Netid")
            || line.starts_with("State")
            || line.starts_with("Proto")
        {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 6 {
            continue;
        }
        let netid = tokens[0].to_ascii_lowercase();
        let is_tcp = netid.starts_with("tcp");
        let is_udp = netid.starts_with("udp");
        if !is_tcp && !is_udp {
            continue;
        }
        let state = tokens[1].to_owned();
        let local_raw = tokens[4];
        let peer_raw = tokens[5];
        let Some((local_address, local_port, local_v6)) = split_host_port(local_raw) else {
            continue;
        };
        let (peer_address, peer_port, peer_v6) = parse_optional_peer(peer_raw);
        let is_v6 = local_v6 || peer_v6 || netid.ends_with('6');
        let protocol = socket_protocol(is_tcp, is_v6);
        let process_col = if tokens.len() > 6 {
            tokens[6..].join(" ")
        } else {
            String::new()
        };
        let (pid, process_name) = parse_ss_users(&process_col);
        entries.push(NetworkPortEntry {
            protocol,
            local_address,
            local_port,
            peer_address,
            peer_port,
            state,
            pid,
            process_name,
        });
    }
    normalize_port_entries(entries)
}

/// Parses Linux/BusyBox `netstat -tulnp` / `netstat -tuln` stdout into [`NetworkPortEntry`] rows.
#[must_use]
pub fn parse_netstat_ports(text: &str) -> Vec<NetworkPortEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("Active ")
            || line.starts_with("Proto")
            || line.starts_with("Kernel")
        {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 5 {
            continue;
        }
        let proto_tok = tokens[0].to_ascii_lowercase();
        let is_tcp = proto_tok.starts_with("tcp");
        let is_udp = proto_tok.starts_with("udp");
        if !is_tcp && !is_udp {
            continue;
        }
        let Some((local_address, local_port, local_v6)) = split_host_port(tokens[3]) else {
            continue;
        };
        let (peer_address, peer_port, peer_v6) = parse_optional_peer(tokens[4]);
        let is_v6 = proto_tok.ends_with('6') || local_v6 || peer_v6;
        let protocol = socket_protocol(is_tcp, is_v6);

        let (state, pid_program_tok) = if is_tcp {
            let st = tokens.get(5).copied().unwrap_or("LISTEN").to_owned();
            let pp = tokens.get(6).copied().unwrap_or("");
            (st, pp)
        } else {
            // UDP lines in `netstat -tulnp` omit the state column when unconnected.
            let fifth = tokens.get(5).copied().unwrap_or("");
            if fifth.contains('/') || fifth == "-" || fifth.is_empty() {
                ("UNCONN".to_owned(), fifth)
            } else {
                (fifth.to_owned(), tokens.get(6).copied().unwrap_or(""))
            }
        };
        let (pid, process_name) = parse_netstat_pid_program(pid_program_tok);
        entries.push(NetworkPortEntry {
            protocol,
            local_address,
            local_port,
            peer_address,
            peer_port,
            state,
            pid,
            process_name,
        });
    }
    normalize_port_entries(entries)
}

/// Parses Windows `netstat -ano` stdout into listening TCP and bound UDP [`NetworkPortEntry`] rows.
#[must_use]
pub fn parse_windows_netstat_ports(text: &str) -> Vec<NetworkPortEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        let proto = tokens[0].to_ascii_uppercase();
        if proto == "TCP" {
            if tokens.len() < 5 {
                continue;
            }
            let state_raw = tokens[3].to_ascii_uppercase();
            if state_raw != "LISTENING" {
                continue;
            }
            let Some((local_address, local_port, is_v6)) = split_host_port(tokens[1]) else {
                continue;
            };
            let pid = tokens[4].parse::<u32>().ok().filter(|&p| p > 0);
            entries.push(NetworkPortEntry {
                protocol: socket_protocol(true, is_v6),
                local_address,
                local_port,
                peer_address: None,
                peer_port: None,
                state: "LISTEN".to_owned(),
                pid,
                process_name: None,
            });
        } else if proto == "UDP" {
            let Some((local_address, local_port, is_v6)) = split_host_port(tokens[1]) else {
                continue;
            };
            let pid = tokens[3].parse::<u32>().ok().filter(|&p| p > 0);
            entries.push(NetworkPortEntry {
                protocol: socket_protocol(false, is_v6),
                local_address,
                local_port,
                peer_address: None,
                peer_port: None,
                state: "UNCONN".to_owned(),
                pid,
                process_name: None,
            });
        }
    }
    normalize_port_entries(entries)
}

/// Parses macOS/BSD `lsof -nP -iTCP -sTCP:LISTEN -iUDP` stdout into [`NetworkPortEntry`] rows.
#[must_use]
pub fn parse_lsof_ports(text: &str) -> Vec<NetworkPortEntry> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("COMMAND") {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        // COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME [(STATE)]
        if tokens.len() < 9 {
            continue;
        }
        let process_name = Some(tokens[0].replace("\\x20", " "));
        let pid = tokens[1].parse::<u32>().ok();
        let ip_type = tokens[4].to_ascii_uppercase();
        let node = tokens[7].to_ascii_uppercase();
        let is_tcp = node == "TCP";
        let is_udp = node == "UDP";
        if !is_tcp && !is_udp {
            continue;
        }
        let name_tok = tokens[8];
        // Skip connected peer arrows (e.g. `127.0.0.1:51000->1.1.1.1:53`) in listening view.
        if name_tok.contains("->") {
            continue;
        }
        let Some((mut local_address, local_port, parsed_v6)) = split_host_port(name_tok) else {
            continue;
        };
        let is_v6 = ip_type == "IPV6" || parsed_v6;
        if local_address == "*" {
            local_address = if is_v6 {
                "::".to_owned()
            } else {
                "0.0.0.0".to_owned()
            };
        }
        let state = tokens
            .get(9)
            .map(|s| s.trim_matches(|c| c == '(' || c == ')').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if is_tcp {
                    "LISTEN".to_owned()
                } else {
                    "UNCONN".to_owned()
                }
            });
        entries.push(NetworkPortEntry {
            protocol: socket_protocol(is_tcp, is_v6),
            local_address,
            local_port,
            peer_address: None,
            peer_port: None,
            state,
            pid,
            process_name,
        });
    }
    normalize_port_entries(entries)
}

const fn socket_protocol(is_tcp: bool, is_v6: bool) -> SocketProtocol {
    match (is_tcp, is_v6) {
        (true, false) => SocketProtocol::Tcp,
        (true, true) => SocketProtocol::Tcp6,
        (false, false) => SocketProtocol::Udp,
        (false, true) => SocketProtocol::Udp6,
    }
}

fn split_host_port(raw: &str) -> Option<(String, u16, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "*" || trimmed == "*:*" {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (addr_part, after_bracket) = rest.split_once(']')?;
        // Handle standard `[::]:80`, `[fe80::1%eth0]:53`, and Linux iproute2 `ss`
        // scoped IPv6 format `[fe80::1]%eth0:53` / `[::]%vrf0:22`.
        let port_part = if let Some(port) = after_bracket.strip_prefix(':') {
            port
        } else {
            let scoped = after_bracket.strip_prefix('%')?;
            scoped.split_once(':')?.1
        };
        let port = port_part.parse::<u16>().ok()?;
        let addr = strip_zone_id(addr_part).to_owned();
        return Some((addr, port, true));
    }
    let (addr_part, port_part) = trimmed.rsplit_once(':')?;
    let port = port_part.parse::<u16>().ok()?;
    let cleaned_addr = strip_zone_id(addr_part);
    let is_v6 = cleaned_addr.contains(':');
    let normalized = if cleaned_addr == "*" {
        "*".to_owned()
    } else {
        cleaned_addr.to_owned()
    };
    Some((normalized, port, is_v6))
}

fn strip_zone_id(addr: &str) -> &str {
    addr.split('%').next().unwrap_or(addr)
}

fn parse_optional_peer(raw: &str) -> (Option<String>, Option<u16>, bool) {
    let trimmed = raw.trim();
    let is_v6 = trimmed.starts_with('[') || trimmed.matches(':').count() >= 2;
    if trimmed.is_empty()
        || trimmed == "*"
        || trimmed == "*:*"
        || trimmed == "0.0.0.0:*"
        || trimmed == "0.0.0.0:0"
        || trimmed == "[::]:*"
        || trimmed == "[::]:0"
        || trimmed == ":::*"
    {
        return (None, None, is_v6);
    }
    match split_host_port(trimmed) {
        Some((addr, port, v6)) => (Some(addr), Some(port), v6),
        None => (None, None, is_v6),
    }
}

fn parse_ss_users(text: &str) -> (Option<u32>, Option<String>) {
    let Some(start) = text.find("users:(") else {
        return (None, None);
    };
    let slice = &text[start + "users:(".len()..];
    let name = slice.find('"').and_then(|q1| {
        let after = &slice[q1 + 1..];
        after.find('"').map(|q2| after[..q2].to_owned())
    });
    let pid = slice.find("pid=").and_then(|pos| {
        let digits: String = slice[pos + 4..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse::<u32>().ok()
    });
    (pid, name.filter(|s| !s.is_empty()))
}

fn parse_netstat_pid_program(token: &str) -> (Option<u32>, Option<String>) {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed == "-" {
        return (None, None);
    }
    let Some((pid_str, prog)) = trimmed.split_once('/') else {
        return (None, None);
    };
    let pid = pid_str.trim().parse::<u32>().ok();
    let name = prog
        .trim()
        .trim_end_matches(':')
        .split_whitespace()
        .next()
        .map(str::to_owned)
        .filter(|s| !s.is_empty());
    (pid, name)
}

fn normalize_port_entries(mut entries: Vec<NetworkPortEntry>) -> Vec<NetworkPortEntry> {
    entries.sort_by(|a, b| {
        a.local_port
            .cmp(&b.local_port)
            .then_with(|| a.protocol.cmp(&b.protocol))
            .then_with(|| a.local_address.cmp(&b.local_address))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    entries.dedup();
    entries
}

// ---------------------------------------------------------------------------
// Container Live Stats, Structured Ports & Mounts (R9, R10)
// ---------------------------------------------------------------------------

/// One structured published or exposed port mapping extracted from container output (R9, R10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerPortMapping {
    /// Host bind IP (e.g. `"0.0.0.0"`, `"127.0.0.1"`, `"::"`), `None` if unpublished or omitted.
    pub host_ip: Option<String>,
    /// Published host port, `None` when exposed inside the container network only.
    pub host_port: Option<u16>,
    /// Container port number.
    pub container_port: u16,
    /// Protocol (`"tcp"`, `"udp"`, `"sctp"`).
    pub protocol: String,
}

impl ContainerPortMapping {
    /// Whether this port is published on the host.
    #[must_use]
    pub const fn is_published(&self) -> bool {
        self.host_port.is_some()
    }

    /// Suggested remote `(host, port)` target for an SSH local port forward (R10).
    ///
    /// Returns `None` for unpublished ports or non-TCP protocols. Wildcard host IPs
    /// (`0.0.0.0`, `::`, `None`) normalize to `"127.0.0.1"`.
    #[must_use]
    pub fn forward_target(&self) -> Option<(String, u16)> {
        if !self.protocol.eq_ignore_ascii_case("tcp") {
            return None;
        }
        let port = self.host_port?;
        let host = match self.host_ip.as_deref() {
            None | Some("" | "*" | "0.0.0.0" | "::" | "[::]") => "127.0.0.1",
            Some(explicit) => explicit,
        };
        Some((host.to_owned(), port))
    }
}

impl ContainerInfo {
    /// Extracts structured port mappings from [`Self::ports`].
    #[must_use]
    pub fn port_mappings(&self) -> Vec<ContainerPortMapping> {
        parse_container_ports(&self.ports)
    }
}

/// Parses Docker and Podman `Ports` strings into structured [`ContainerPortMapping`] entries.
///
/// Handles IPv4 (`0.0.0.0:8080->80/tcp`), IPv6 (`[::]:8080->80/tcp`, `:::8080->80/tcp`),
/// host-less Podman mappings (`8080->80/tcp`), exposed-only ports (`443/tcp`), and bounded
/// port ranges (`8000-8002->8000-8002/tcp`).
#[must_use]
pub fn parse_container_ports(raw: &str) -> Vec<ContainerPortMapping> {
    const MAX_RANGE_EXPANSION: u16 = 64;

    let mut out = Vec::new();
    for segment in raw.split(',') {
        let item = segment.trim();
        if item.is_empty() {
            continue;
        }
        if let Some((host_part, container_part)) = item.split_once("->") {
            let (container_spec, proto) = split_port_proto(container_part.trim());
            let Some((c_start, c_end)) = parse_port_or_range(container_spec) else {
                continue;
            };
            let (host_ip, host_spec) = split_container_host_spec(host_part.trim());
            let Some((h_start, h_end)) = parse_port_or_range(host_spec) else {
                continue;
            };
            let h_span = h_end.saturating_sub(h_start);
            let c_span = c_end.saturating_sub(c_start);
            let count = if h_span == c_span && h_span < MAX_RANGE_EXPANSION {
                h_span + 1
            } else {
                1
            };
            for offset in 0..count {
                out.push(ContainerPortMapping {
                    host_ip: host_ip.clone(),
                    host_port: Some(h_start + offset),
                    container_port: c_start + offset,
                    protocol: proto.clone(),
                });
            }
        } else {
            let (container_spec, proto) = split_port_proto(item);
            let Some((c_start, c_end)) = parse_port_or_range(container_spec) else {
                continue;
            };
            let span = c_end.saturating_sub(c_start);
            let count = if span < MAX_RANGE_EXPANSION {
                span + 1
            } else {
                1
            };
            for offset in 0..count {
                out.push(ContainerPortMapping {
                    host_ip: None,
                    host_port: None,
                    container_port: c_start + offset,
                    protocol: proto.clone(),
                });
            }
        }
    }
    out
}

fn split_port_proto(spec: &str) -> (&str, String) {
    match spec.split_once('/') {
        Some((ports, proto)) if !proto.is_empty() => {
            (ports.trim(), proto.trim().to_ascii_lowercase())
        }
        _ => (spec.trim(), "tcp".to_owned()),
    }
}

fn split_container_host_spec(host_part: &str) -> (Option<String>, &str) {
    if let Some(rest) = host_part.strip_prefix('[')
        && let Some((ip, port_spec)) = rest.rsplit_once("]:")
    {
        return (Some(ip.to_owned()), port_spec.trim());
    }
    if let Some((ip, port_spec)) = host_part.rsplit_once(':') {
        let ip = ip.trim();
        let host_ip = (!ip.is_empty()).then(|| ip.to_owned());
        return (host_ip, port_spec.trim());
    }
    (None, host_part)
}

fn parse_port_or_range(spec: &str) -> Option<(u16, u16)> {
    if let Some((a, b)) = spec.split_once('-') {
        let start = a.trim().parse::<u16>().ok()?;
        let end = b.trim().parse::<u16>().ok()?;
        (start <= end).then_some((start, end))
    } else {
        let port = spec.trim().parse::<u16>().ok()?;
        Some((port, port))
    }
}

/// One mount/bind/volume summary attached to a container (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerMountSummary {
    /// Mount type (`"bind"`, `"volume"`, `"tmpfs"`, etc.).
    pub mount_type: String,
    /// Host path or named volume.
    pub source: String,
    /// Destination path inside the container.
    pub destination: String,
    /// Whether the mount is read-only, when reported.
    pub read_only: Option<bool>,
}

/// Live resource utilization for one running container from `stats --no-stream` (R9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContainerLiveStats {
    /// Container identifier (short or full).
    pub id: String,
    /// Container name (leading `/` stripped).
    pub name: String,
    /// CPU utilization percentage (may exceed 100% on multi-core containers).
    pub cpu_percent: Option<f32>,
    /// Memory utilization percentage (`0.0..=100.0`).
    pub mem_percent: Option<f32>,
    /// Parsed memory used in bytes.
    pub mem_used_bytes: Option<u64>,
    /// Parsed memory limit in bytes.
    pub mem_limit_bytes: Option<u64>,
    /// Human-readable memory usage string (e.g. `"128MiB / 2GiB"`).
    pub mem_usage_text: String,
    /// Human-readable network I/O summary (e.g. `"1.2MB / 850kB"`).
    pub net_io_text: String,
    /// Human-readable block I/O summary (e.g. `"4.1MB / 12MB"`).
    pub block_io_text: String,
    /// Parsed network `(rx_bytes, tx_bytes)` totals when available.
    pub net_io_bytes: Option<(u64, u64)>,
    /// Parsed block `(read_bytes, write_bytes)` totals when available.
    pub block_io_bytes: Option<(u64, u64)>,
    /// Running PID count inside the container, when reported.
    pub pids: Option<u64>,
}

/// Optional live stats and mount summaries for containers, isolated per sub-probe (R9).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerRuntimeDetails {
    /// Live resource stats for running containers (`docker/podman stats --no-stream`).
    pub stats: MonitorModuleStatus<Vec<ContainerLiveStats>>,
    /// Per-container mount summaries keyed by container ID.
    pub mounts: MonitorModuleStatus<HashMap<String, Vec<ContainerMountSummary>>>,
}

impl ContainerRuntimeDetails {
    /// Looks up live stats for a container ID (supporting 12-char short/full ID prefix matching).
    #[must_use]
    pub fn stats_for(&self, container_id: &str) -> Option<&ContainerLiveStats> {
        self.stats
            .data()?
            .iter()
            .find(|entry| match_container_id(&entry.id, container_id))
    }

    /// Looks up mount summaries for a container ID (supporting short/full ID prefix matching).
    #[must_use]
    pub fn mounts_for(&self, container_id: &str) -> Option<&[ContainerMountSummary]> {
        let map = self.mounts.data()?;
        map.iter()
            .find(|(id, _)| match_container_id(id, container_id))
            .map(|(_, mounts)| mounts.as_slice())
    }
}

/// Returns `true` when two container IDs are equal or share an unambiguous short-ID prefix.
#[must_use]
pub fn match_container_id(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let min_len = a.len().min(b.len());
    min_len >= 8 && (a.starts_with(b) || b.starts_with(a))
}

/// Direct argv arguments (after `docker`/`podman`) for a single non-streaming live stats snapshot.
#[must_use]
pub const fn container_stats_args() -> &'static [&'static str] {
    &["stats", "--no-stream", "--format", "{{json .}}"]
}

/// Builds the read-only remote command for one container live-stats snapshot.
#[must_use]
pub fn container_stats_command(engine: ContainerEngine, privilege: ContainerPrivilege) -> String {
    format!(
        "{}{} stats --no-stream --format '{{{{json .}}}}'",
        privilege.non_interactive_prefix(),
        engine.cli_name()
    )
}

/// Direct argv arguments (after `docker`/`podman`) to inspect mount summaries for `container_ids`.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_ids` is empty or contains an
/// invalid container reference.
pub fn container_inspect_mounts_args(container_ids: &[&str]) -> Result<Vec<String>, MonitorError> {
    if container_ids.is_empty() {
        return Err(MonitorError::InvalidArgument(
            "at least one container identifier is required".to_owned(),
        ));
    }
    let mut args = vec![
        "inspect".to_owned(),
        "--format".to_owned(),
        "{{.Id}}\t{{json .Mounts}}".to_owned(),
    ];
    for id in container_ids {
        validate_container_ref(id)?;
        args.push((*id).to_owned());
    }
    Ok(args)
}

/// Builds the read-only remote command to inspect mount summaries for `container_ids`.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `container_ids` is empty or contains an
/// invalid container reference.
pub fn container_inspect_mounts_command(
    engine: ContainerEngine,
    privilege: ContainerPrivilege,
    container_ids: &[&str],
) -> Result<String, MonitorError> {
    if container_ids.is_empty() {
        return Err(MonitorError::InvalidArgument(
            "at least one container identifier is required".to_owned(),
        ));
    }
    let mut quoted = Vec::with_capacity(container_ids.len());
    for id in container_ids {
        validate_container_ref(id)?;
        quoted.push(shell_single_quote(id));
    }
    Ok(format!(
        "{}{} inspect --format '{{{{.Id}}}}\\t{{{{json .Mounts}}}}' {}",
        privilege.non_interactive_prefix(),
        engine.cli_name(),
        quoted.join(" ")
    ))
}

/// Parses Docker NDJSON or Podman JSON output from `stats --no-stream --format '{{json .}}'`.
///
/// # Errors
///
/// Returns [`MonitorError::CommandFailed`] when the output is malformed JSON.
pub fn parse_container_stats(raw: &str) -> Result<Vec<ContainerLiveStats>, MonitorError> {
    let records = parse_json_records(raw)?;
    Ok(records
        .into_iter()
        .filter_map(parse_container_stat_value)
        .collect())
}

fn parse_container_stat_value(value: Value) -> Option<ContainerLiveStats> {
    let obj = value.as_object()?;
    let id = str_field(obj, &["ID", "Id", "id", "Container", "container"])?;
    let name = str_field(obj, &["Name", "name", "Container"])
        .unwrap_or_else(|| id.clone())
        .trim_start_matches('/')
        .to_owned();
    let cpu_percent =
        str_field(obj, &["CPUPerc", "cpu_percent", "CPU"]).and_then(|s| parse_percent_text(&s));
    let mem_percent = str_field(obj, &["MemPerc", "mem_percent", "MemPercent"])
        .and_then(|s| parse_percent_text(&s));
    let mem_usage_text = str_field(obj, &["MemUsage", "mem_usage"]).unwrap_or_default();
    let (mem_used_bytes, mem_limit_bytes) = match parse_byte_pair(&mem_usage_text) {
        Some((used, limit)) => (Some(used), Some(limit)),
        None => (None, None),
    };
    let net_io_text = str_field(obj, &["NetIO", "net_io"]).unwrap_or_default();
    let net_io_bytes = parse_byte_pair(&net_io_text);
    let block_io_text = str_field(obj, &["BlockIO", "block_io"]).unwrap_or_default();
    let block_io_bytes = parse_byte_pair(&block_io_text);
    let pids = str_field(obj, &["PIDs", "pids", "Pids"]).and_then(|s| s.trim().parse::<u64>().ok());

    Some(ContainerLiveStats {
        id,
        name,
        cpu_percent,
        mem_percent,
        mem_used_bytes,
        mem_limit_bytes,
        mem_usage_text,
        net_io_text,
        block_io_text,
        net_io_bytes,
        block_io_bytes,
        pids,
    })
}

/// Parses output from [`container_inspect_mounts_command`] or raw `docker/podman inspect` JSON
/// into a map of `container_id -> Vec<ContainerMountSummary>`.
///
/// # Errors
///
/// Returns [`MonitorError::CommandFailed`] when the output is malformed JSON.
pub fn parse_container_mounts(
    raw: &str,
) -> Result<HashMap<String, Vec<ContainerMountSummary>>, MonitorError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out: HashMap<String, Vec<ContainerMountSummary>> = HashMap::new();
    // Raw `docker/podman inspect` JSON array/object form.
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        for record in parse_json_records(trimmed)? {
            let Some(obj) = record.as_object() else {
                continue;
            };
            let Some(id) = str_field(obj, &["Id", "ID", "id"]) else {
                continue;
            };
            let mounts = obj
                .get("Mounts")
                .or_else(|| obj.get("mounts"))
                .map(parse_mount_array_value)
                .unwrap_or_default();
            out.insert(id, mounts);
        }
        return Ok(out);
    }

    // Compact `<id>\t<json_mounts>` format (also tolerates literal `\t` escape if shell echoed it).
    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((id_part, json_part)) = line
            .split_once('\t')
            .or_else(|| line.split_once("\\t"))
            .or_else(|| line.split_once(' '))
        else {
            continue;
        };
        let id = id_part.trim();
        if id.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(json_part.trim()).map_err(|error| {
            MonitorError::CommandFailed {
                detail: format!("malformed container mounts JSON: {error}"),
            }
        })?;
        out.insert(id.to_owned(), parse_mount_array_value(&value));
    }
    Ok(out)
}

fn parse_mount_array_value(value: &Value) -> Vec<ContainerMountSummary> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let mount_type = str_field(obj, &["Type", "type"]).unwrap_or_default();
            let source = str_field(obj, &["Source", "source", "Name", "name"]).unwrap_or_default();
            let destination = str_field(obj, &["Destination", "destination", "Target", "target"])?;
            let read_only = obj
                .get("RW")
                .or_else(|| obj.get("rw"))
                .and_then(Value::as_bool)
                .map(|rw| !rw)
                .or_else(|| {
                    obj.get("ReadOnly")
                        .or_else(|| obj.get("RO"))
                        .and_then(Value::as_bool)
                });
            Some(ContainerMountSummary {
                mount_type,
                source,
                destination,
                read_only,
            })
        })
        .collect()
}

fn parse_percent_text(raw: &str) -> Option<f32> {
    let cleaned = raw.trim().trim_end_matches('%').trim();
    if cleaned.is_empty() || cleaned == "--" || cleaned.eq_ignore_ascii_case("n/a") {
        return None;
    }
    let val: f32 = cleaned.parse().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

fn parse_byte_pair(raw: &str) -> Option<(u64, u64)> {
    let (left, right) = raw.split_once('/')?;
    Some((parse_human_bytes(left)?, parse_human_bytes(right)?))
}

/// Parses human-readable byte sizes such as `"128MiB"`, `"1.5 GB"`, `"850kB"`, or `"0B"`.
#[must_use]
pub fn parse_human_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "--" || trimmed.eq_ignore_ascii_case("n/a") {
        return None;
    }
    let num_end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(trimmed.len());
    if num_end == 0 {
        return None;
    }
    let value: f64 = trimmed[..num_end].parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let unit = trimmed[num_end..].trim().to_ascii_lowercase();
    let multiplier: f64 = match unit.as_str() {
        "" | "b" => 1.0,
        "kb" | "k" => 1_000.0,
        "kib" => 1_024.0,
        "mb" | "m" => 1_000_000.0,
        "mib" => 1_048_576.0,
        "gb" | "g" => 1_000_000_000.0,
        "gib" => 1_073_741_824.0,
        "tb" | "t" => 1_000_000_000_000.0,
        "tib" => 1_099_511_627_776.0,
        _ => return None,
    };
    let bytes = value * multiplier;
    if !bytes.is_finite() || bytes < 0.0 {
        return None;
    }
    Some(bytes.round() as u64)
}

// ---------------------------------------------------------------------------
// System Services Monitoring (R9, R10)
// ---------------------------------------------------------------------------

/// Normalized high-level status of a system service (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceState {
    /// Service is running / active.
    Active,
    /// Service is in a failed state.
    Failed,
    /// Service is stopped / inactive.
    Inactive,
    /// Service is starting or reloading.
    Activating,
    /// Service is stopping.
    Deactivating,
    /// Any other manager-specific state.
    Other,
}

impl ServiceState {
    /// Short lowercase status label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Failed => "failed",
            Self::Inactive => "inactive",
            Self::Activating => "activating",
            Self::Deactivating => "deactivating",
            Self::Other => "other",
        }
    }
}

/// Service manager detected on the monitored host (R9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceManagerKind {
    /// Linux `systemd`.
    Systemd,
    /// macOS `launchd`.
    Launchd,
    /// Windows Service Control Manager (`sc.exe`).
    WindowsScm,
}

impl ServiceManagerKind {
    /// Display label for the detected service manager.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Launchd => "launchd",
            Self::WindowsScm => "Windows SCM",
        }
    }
}

/// One system service unit or daemon entry (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemServiceEntry {
    /// Service or unit name (e.g. `"nginx.service"`, `"com.apple.mDNSResponder"`, `"Spooler"`).
    pub name: String,
    /// Normalized high-level status.
    pub state: ServiceState,
    /// Manager-specific sub-state (e.g. `"running"`, `"exited"`, `"dead"`, `"STOPPED"`).
    pub sub_state: String,
    /// Load state (e.g. `"loaded"`, `"not-found"`), when reported by `systemd`.
    pub load_state: Option<String>,
    /// Human-readable description or display name.
    pub description: String,
    /// Main process ID, when reported (e.g. `launchd`).
    pub pid: Option<u32>,
}

/// Snapshot of system services produced by one detected service manager (R9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemServiceOverview {
    /// Detected service manager.
    pub manager: ServiceManagerKind,
    /// Service entries.
    pub services: Vec<SystemServiceEntry>,
}

/// Parses output produced by [`SERVICES_PROBE_COMMAND`] into an isolated [`MonitorModuleStatus`].
#[must_use]
pub fn parse_services_probe_output(
    stdout: &str,
    stderr: &str,
) -> MonitorModuleStatus<SystemServiceOverview> {
    let sections = split_sections(stdout);
    if sections.is_empty() {
        return MonitorModuleStatus::unavailable(
            "remote host did not return system service probe markers",
        );
    }
    if sections.contains_key("SVC-UNSUPPORTED") {
        return MonitorModuleStatus::unavailable(
            "systemd (systemctl) is not installed on this host",
        );
    }
    if sections.contains_key("SVC-NO-PID1") {
        return MonitorModuleStatus::unavailable(
            "systemd is not running as PID 1 on this host (for example inside a container or WSL)",
        );
    }
    if sections.contains_key("SVC-ERR") {
        let diag = sanitize_diagnostic(
            stderr,
            sections.get("SVC-SYSTEMD").map_or("", String::as_str),
        );
        let lower = diag.to_ascii_lowercase();
        if lower.contains("permission denied")
            || lower.contains("access denied")
            || lower.contains("not been booted with systemd")
        {
            return MonitorModuleStatus::unavailable(diag);
        }
        return MonitorModuleStatus::error(if diag.is_empty() {
            "systemctl list-units failed".to_owned()
        } else {
            diag
        });
    }
    if let Some(body) = sections.get("SVC-SYSTEMD") {
        return MonitorModuleStatus::Available(SystemServiceOverview {
            manager: ServiceManagerKind::Systemd,
            services: parse_systemd_units(body),
        });
    }
    MonitorModuleStatus::unavailable("no supported service manager section was returned")
}

/// Parses `systemctl list-units --type=service --all --no-pager --no-legend --plain` output.
#[must_use]
pub fn parse_systemd_units(text: &str) -> Vec<SystemServiceEntry> {
    let mut services = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Strip leading bullet markers (`●` or `*`) in case an older systemd ignored `--plain`.
        let line = trimmed.trim_start_matches(['●', '*', ' ']).trim_start();
        if line.is_empty() || line.starts_with("UNIT ") || line.starts_with("LOAD ") {
            continue;
        }
        let Some((fields, description)) = split_n_fields(line, 4) else {
            // Units with empty description still have 4 columns: UNIT LOAD ACTIVE SUB.
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() == 4 {
                services.push(SystemServiceEntry {
                    name: parts[0].to_owned(),
                    load_state: Some(parts[1].to_owned()),
                    state: map_systemd_active_state(parts[2]),
                    sub_state: parts[3].to_owned(),
                    description: String::new(),
                    pid: None,
                });
            }
            continue;
        };
        services.push(SystemServiceEntry {
            name: fields[0].to_owned(),
            load_state: Some(fields[1].to_owned()),
            state: map_systemd_active_state(fields[2]),
            sub_state: fields[3].to_owned(),
            description: description.to_owned(),
            pid: None,
        });
    }
    services
}

fn map_systemd_active_state(active: &str) -> ServiceState {
    match active.to_ascii_lowercase().as_str() {
        "active" => ServiceState::Active,
        "failed" => ServiceState::Failed,
        "inactive" => ServiceState::Inactive,
        "activating" | "reloading" => ServiceState::Activating,
        "deactivating" => ServiceState::Deactivating,
        _ => ServiceState::Other,
    }
}

/// Parses macOS `launchctl list` output into [`SystemServiceEntry`] rows.
#[must_use]
pub fn parse_launchctl_list(text: &str) -> Vec<SystemServiceEntry> {
    let mut services = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("PID") {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        let pid = tokens[0].parse::<u32>().ok().filter(|&p| p > 0);
        let status_code = tokens[1].parse::<i32>().ok();
        let label = tokens[2..].join(" ");
        let (state, sub_state) = if pid.is_some() {
            (ServiceState::Active, "running".to_owned())
        } else {
            match status_code {
                Some(0) | None => (ServiceState::Inactive, "stopped".to_owned()),
                Some(code) if code > 0 => (ServiceState::Failed, format!("exit {code}")),
                Some(sig) => (
                    ServiceState::Inactive,
                    format!("signal {}", sig.unsigned_abs()),
                ),
            }
        };
        services.push(SystemServiceEntry {
            name: label.clone(),
            state,
            sub_state,
            load_state: None,
            description: label,
            pid,
        });
    }
    services.sort_by(|a, b| a.name.cmp(&b.name));
    services
}

/// Parses Windows `sc.exe query state= all` output into [`SystemServiceEntry`] rows.
///
/// Tolerates localized Windows labels by keying on `SERVICE_NAME`, `DISPLAY_NAME`, and
/// the standard ASCII state tokens (`RUNNING`, `STOPPED`, `PAUSED`, `*_PENDING`).
#[must_use]
pub fn parse_windows_sc_query(text: &str) -> Vec<SystemServiceEntry> {
    let mut services = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_display = String::new();
    let mut current_state: Option<(ServiceState, String)> = None;

    let flush = |name: &mut Option<String>,
                 display: &mut String,
                 state: &mut Option<(ServiceState, String)>,
                 out: &mut Vec<SystemServiceEntry>| {
        if let Some(svc_name) = name.take() {
            let (st, sub) = state
                .take()
                .unwrap_or_else(|| (ServiceState::Other, String::new()));
            let desc = if display.is_empty() {
                svc_name.clone()
            } else {
                std::mem::take(display)
            };
            out.push(SystemServiceEntry {
                name: svc_name,
                state: st,
                sub_state: sub,
                load_state: None,
                description: desc,
                pid: None,
            });
        } else {
            display.clear();
            *state = None;
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush(
                &mut current_name,
                &mut current_display,
                &mut current_state,
                &mut services,
            );
            continue;
        }
        if let Some((key, val)) = line.split_once(':') {
            let key_trimmed = key.trim();
            let val_trimmed = val.trim();
            if key_trimmed.eq_ignore_ascii_case("SERVICE_NAME") {
                flush(
                    &mut current_name,
                    &mut current_display,
                    &mut current_state,
                    &mut services,
                );
                if !val_trimmed.is_empty() {
                    current_name = Some(val_trimmed.to_owned());
                }
            } else if key_trimmed.eq_ignore_ascii_case("DISPLAY_NAME") {
                current_display = val_trimmed.to_owned();
            } else if current_name.is_some()
                && current_state.is_none()
                && let Some(parsed) = parse_windows_sc_state_value(val_trimmed)
            {
                current_state = Some(parsed);
            }
        }
    }
    flush(
        &mut current_name,
        &mut current_display,
        &mut current_state,
        &mut services,
    );
    services
}

fn parse_windows_sc_state_value(val: &str) -> Option<(ServiceState, String)> {
    let mut parts = val.split_whitespace();
    let code = parts.next()?.parse::<u32>().ok()?;
    let label = parts.next()?.to_ascii_uppercase();
    let state = match (code, label.as_str()) {
        (4, "RUNNING") => ServiceState::Active,
        (1, "STOPPED") | (7, "PAUSED") => ServiceState::Inactive,
        (2, "START_PENDING") | (5, "CONTINUE_PENDING") => ServiceState::Activating,
        (3, "STOP_PENDING") | (6, "PAUSE_PENDING") => ServiceState::Deactivating,
        _ => return None,
    };
    Some((state, label.to_ascii_lowercase()))
}

/// Confirmed lifecycle operation on a system service (R8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServiceAction {
    /// Start an inactive or failed service.
    Start,
    /// Stop an active service.
    Stop,
    /// Restart a service.
    Restart,
    /// Reload a service's configuration without full restart (supported on `systemd`).
    Reload,
}

impl ServiceAction {
    /// All service lifecycle actions in display order.
    pub const ALL: [Self; 4] = [Self::Start, Self::Stop, Self::Restart, Self::Reload];

    /// Stable lowercase identifier for selectors and command verbs.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Reload => "reload",
        }
    }

    /// `systemctl` subcommand verb.
    #[must_use]
    pub const fn systemctl_verb(self) -> &'static str {
        self.id()
    }

    /// Every service lifecycle change requires explicit user confirmation.
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        true
    }

    /// Whether `manager` supports this lifecycle action natively.
    #[must_use]
    pub const fn supported_by(self, manager: ServiceManagerKind) -> bool {
        match manager {
            ServiceManagerKind::Systemd => true,
            ServiceManagerKind::Launchd | ServiceManagerKind::WindowsScm => {
                !matches!(self, Self::Reload)
            }
        }
    }
}

/// Explicit privilege mode for remote SSH `systemctl` lifecycle actions (never escalates silently).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServicePrivilege {
    /// Run as the SSH login user without `sudo`.
    #[default]
    CurrentUser,
    /// Prefix with non-interactive `sudo -n` only when explicitly selected by the user.
    Sudo,
}

impl ServicePrivilege {
    /// Short human-readable label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CurrentUser => "current user",
            Self::Sudo => "sudo -n",
        }
    }
}

/// Validates a systemd/service unit name before building a log or lifecycle command.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `name` is empty, starts with `-`, or
/// contains disallowed characters.
pub fn validate_service_name(name: &str) -> Result<(), MonitorError> {
    if name.is_empty() || name.len() > 256 {
        return Err(MonitorError::InvalidArgument(
            "service name must be 1..=256 characters".to_owned(),
        ));
    }
    if name.starts_with('-') {
        return Err(MonitorError::InvalidArgument(
            "service name must not start with '-'".to_owned(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':'))
    {
        return Err(MonitorError::InvalidArgument(format!(
            "service name contains disallowed characters: '{name}'"
        )));
    }
    Ok(())
}

/// Builds a shell-safe remote SSH `systemctl` lifecycle command for `unit` (R8).
///
/// Always validates `unit` via [`validate_service_name`] and single-quotes it so shell
/// metacharacters can never be injected. Never persists or enables units.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `unit` fails validation.
pub fn service_action_command(
    unit: &str,
    action: ServiceAction,
    privilege: ServicePrivilege,
) -> Result<String, MonitorError> {
    validate_service_name(unit)?;
    let prefix = match privilege {
        ServicePrivilege::CurrentUser => "LC_ALL=C systemctl",
        ServicePrivilege::Sudo => "LC_ALL=C sudo -n systemctl",
    };
    Ok(format!(
        "{prefix} {} {}",
        action.systemctl_verb(),
        shell_single_quote(unit)
    ))
}

/// Builds direct-argv step(s) (never a shell, never `sudo`) to execute `action` on a local
/// service managed by `manager` (R8).
///
/// Returns one or two argv lists (e.g. `stop` followed by `start` for `Restart` on
/// `launchd` and Windows SCM).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `unit` fails validation, or
/// [`MonitorError::Unsupported`] if `manager` does not support `action`.
pub fn service_action_args(
    manager: ServiceManagerKind,
    unit: &str,
    action: ServiceAction,
) -> Result<Vec<Vec<String>>, MonitorError> {
    validate_service_name(unit)?;
    if !action.supported_by(manager) {
        return Err(MonitorError::Unsupported(format!(
            "{} does not support {}",
            manager.label(),
            action.id()
        )));
    }
    match manager {
        ServiceManagerKind::Systemd => Ok(vec![vec![
            action.systemctl_verb().to_owned(),
            unit.to_owned(),
        ]]),
        ServiceManagerKind::Launchd => match action {
            ServiceAction::Start => Ok(vec![vec!["start".to_owned(), unit.to_owned()]]),
            ServiceAction::Stop => Ok(vec![vec!["stop".to_owned(), unit.to_owned()]]),
            ServiceAction::Restart => Ok(vec![
                vec!["stop".to_owned(), unit.to_owned()],
                vec!["start".to_owned(), unit.to_owned()],
            ]),
            ServiceAction::Reload => Err(MonitorError::Unsupported(
                "launchd does not support reload".to_owned(),
            )),
        },
        ServiceManagerKind::WindowsScm => match action {
            ServiceAction::Start => Ok(vec![vec!["start".to_owned(), unit.to_owned()]]),
            ServiceAction::Stop => Ok(vec![vec!["stop".to_owned(), unit.to_owned()]]),
            ServiceAction::Restart => Ok(vec![
                vec!["stop".to_owned(), unit.to_owned()],
                vec!["start".to_owned(), unit.to_owned()],
            ]),
            ServiceAction::Reload => Err(MonitorError::Unsupported(
                "Windows SCM does not support reload".to_owned(),
            )),
        },
    }
}

/// Classifies a failed service lifecycle command into an actionable [`MonitorError`],
/// surfacing permission diagnostics clearly (R8).
#[must_use]
pub fn classify_service_action_error(
    manager: ServiceManagerKind,
    action: ServiceAction,
    unit: &str,
    privilege: ServicePrivilege,
    stderr: &str,
    stdout: &str,
) -> MonitorError {
    let diag = sanitize_diagnostic(stderr, stdout);
    let lower = diag.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("access denied")
        || lower.contains("access is denied")
        || lower.contains("error 5")
        || lower.contains("interactive authentication required")
        || lower.contains("authentication is required")
        || lower.contains("a password is required")
        || lower.contains("not in the sudoers")
        || lower.contains("operation not permitted")
        || lower.contains("polkit")
    {
        let hint = match (manager, privilege) {
            (ServiceManagerKind::Systemd, ServicePrivilege::CurrentUser) => {
                "Permission denied — try switching to sudo or running as a privileged account."
            }
            (ServiceManagerKind::Systemd, ServicePrivilege::Sudo) => {
                "Permission denied — passwordless sudo (-n) is not permitted for systemctl on this host."
            }
            (ServiceManagerKind::WindowsScm, _) => {
                "Permission denied — administrator privileges are required to control Windows services."
            }
            (ServiceManagerKind::Launchd, _) => {
                "Permission denied — elevated privileges are required to control this launchd service."
            }
        };
        let detail = if diag.is_empty() {
            hint.to_owned()
        } else {
            format!("{hint} ({diag})")
        };
        return MonitorError::CommandFailed { detail };
    }
    if lower.contains("not applicable") || lower.contains("reload is not applicable") {
        return MonitorError::Unsupported(if diag.is_empty() {
            format!(
                "{} does not support {} for {unit}",
                manager.label(),
                action.id()
            )
        } else {
            diag
        });
    }
    MonitorError::CommandFailed {
        detail: if diag.is_empty() {
            format!("{} {} {unit} failed", manager.label(), action.id())
        } else {
            diag
        },
    }
}

/// Builds a read-only interactive `journalctl` command to view a systemd unit's logs (R9, R10).
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `unit` fails validation.
pub fn service_logs_command(unit: &str, lines: u32, follow: bool) -> Result<String, MonitorError> {
    validate_service_name(unit)?;
    let follow_flag = if follow { " -f" } else { "" };
    Ok(format!(
        "journalctl -u {} -n {lines} --no-pager{follow_flag}",
        shell_single_quote(unit)
    ))
}

/// Builds direct argv arguments (after `journalctl`) to view a local systemd unit's logs.
///
/// # Errors
///
/// Returns [`MonitorError::InvalidArgument`] if `unit` fails validation.
pub fn service_logs_args(
    unit: &str,
    lines: u32,
    follow: bool,
) -> Result<Vec<String>, MonitorError> {
    validate_service_name(unit)?;
    let mut args = vec![
        "-u".to_owned(),
        unit.to_owned(),
        "-n".to_owned(),
        lines.to_string(),
        "--no-pager".to_owned(),
    ];
    if follow {
        args.push("-f".to_owned());
    }
    Ok(args)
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

    #[test]
    fn sampler_retains_900_points_and_slices_time_windows_preserving_gaps() {
        let mut sampler = ResourceSampler::default();
        assert_eq!(DEFAULT_HISTORY_CAPACITY, 900);
        assert_eq!(sampler.capacity(), 900);

        // Record 950 points (1s apart), including explicit gaps inside the last minute.
        for i in 0..950_u64 {
            let ts = 1_000_000 + i * 1_000;
            if i == 920 || i == 935 {
                sampler.record_gap(ts);
            } else {
                let snap = ResourceSnapshot {
                    captured_at_ms: ts,
                    host: HostSystemInfo::default(),
                    cpu_percent: Some((i % 100) as f32),
                    cpu_breakdown: None,
                    memory: Some(MemoryUsage {
                        total_bytes: 1000,
                        used_bytes: 500,
                        available_bytes: 500,
                        cached_bytes: None,
                        usage_percent: 50.0,
                    }),
                    swap: None,
                    disks: Vec::new(),
                    net: Vec::new(),
                };
                sampler.record_snapshot(&snap);
            }
        }

        assert_eq!(sampler.history().len(), 900);
        assert_eq!(sampler.history().front().unwrap().captured_at_ms, 1_050_000);
        assert_eq!(sampler.history().back().unwrap().captured_at_ms, 1_949_000);

        let one_min = sampler.cpu_series(MonitorTimeWindow::OneMinute);
        let five_min = sampler.cpu_series(MonitorTimeWindow::FiveMinutes);
        let fifteen_min = sampler.cpu_series(MonitorTimeWindow::FifteenMinutes);
        // Inclusive window [latest - span, latest]: 61, 301, 900 points.
        assert_eq!(one_min.len(), 61);
        assert_eq!(five_min.len(), 301);
        assert_eq!(fifteen_min.len(), 900);

        // Gaps at i=920 (ts=1_920_000) and i=935 (ts=1_935_000) stay None without zero fabrication.
        assert_eq!(
            one_min.iter().find(|&&(ts, _)| ts == 1_920_000),
            Some(&(1_920_000, None))
        );
        assert_eq!(
            one_min.iter().find(|&&(ts, _)| ts == 1_935_000),
            Some(&(1_935_000, None))
        );

        let stats = compute_trend_stats_f32(&one_min);
        assert_eq!(stats.sample_count, 59);
        assert_eq!(stats.latest, Some(49.0));
        assert!(stats.peak.unwrap() >= stats.average.unwrap());
    }

    #[test]
    fn extended_resource_probe_parses_per_core_cpu_and_disk_io_deltas_and_gaps() {
        let t1 = "\
---SL:HOST---
node-1
---SL:STAT---
cpu  1000 0 200 8800 0 0 0 0
cpu0 500 0 100 4400 0 0 0 0
cpu1 500 0 100 4400 0 0 0 0
---SL:MEMINFO---
MemTotal: 8000000 kB
MemAvailable: 4000000 kB
---SL:DISKSTATS---
   7       0 loop0 10 0 100 0 0 0 0 0 0 0 0
   8       0 sda 100 0 2000 10 50 0 1000 20 0 500 500
   8       1 sda1 100 0 2000 10 50 0 1000 20 0 500 500
 259       0 nvme0n1 10 0 4000 5 10 0 2000 5 1 200 200
 259       1 nvme0n1p1 10 0 4000 5 10 0 2000 5 1 200 200
 202       1 xvda1 5 0 1000 1 5 0 500 1 0 100 100
---SL:END---
";
        let t2 = "\
---SL:HOST---
node-1
---SL:STAT---
cpu  1300 0 300 9400 0 0 0 0
cpu0 700 0 150 4550 0 0 0 0
cpu1 600 0 150 4850 0 0 0 0
---SL:MEMINFO---
MemTotal: 8000000 kB
MemAvailable: 4000000 kB
---SL:DISKSTATS---
   8       0 sda 120 0 6000 20 70 0 3000 40 0 1500 1500
   8       1 sda1 120 0 6000 20 70 0 3000 40 0 1500 1500
 259       0 nvme0n1 10 0 1000 5 10 0 2000 5 0 200 200
 259       1 nvme0n1p1 10 0 1000 5 10 0 2000 5 0 200 200
 202       1 xvda1 10 0 2000 2 10 0 1500 2 0 300 300
---SL:END---
";
        let s1 = parse_extended_resource_sample(t1, 10_000).expect("s1");
        let disks1 = s1.disk_io.data().expect("disk_io available");
        let dev_names: Vec<&str> = disks1.iter().map(|d| d.device.as_str()).collect();
        // loop0 skipped; sda1 & nvme0n1p1 skipped (parent present); orphan xvda1 retained.
        assert_eq!(dev_names, vec!["nvme0n1", "sda", "xvda1"]);

        let mut sampler = ResourceSampler::default();
        let snap1 = sampler.record_extended_sample(s1);
        let cores1 = snap1.cpu_cores.data().expect("cores");
        assert_eq!(cores1.len(), 2);
        assert!(cores1.iter().all(|c| c.usage_percent.is_none()));
        assert!(
            snap1
                .disk_io
                .data()
                .unwrap()
                .iter()
                .all(|d| d.read_bytes_per_sec.is_none() && d.write_bytes_per_sec.is_none())
        );

        let s2 = parse_extended_resource_sample(t2, 12_000).expect("s2");
        let snap2 = sampler.record_extended_sample(s2);
        let cores2 = snap2.cpu_cores.data().expect("cores");
        // cpu0: +200 user, +50 sys, +150 idle => 250 / 400 = 62.5%
        assert!((cores2[0].usage_percent.unwrap() - 62.5).abs() < 0.1);
        // cpu1: +100 user, +50 sys, +450 idle => 150 / 600 = 25.0%
        assert!((cores2[1].usage_percent.unwrap() - 25.0).abs() < 0.1);

        let rates2 = snap2.disk_io.data().expect("disk rates");
        let sda = rates2.iter().find(|d| d.device == "sda").expect("sda");
        // +4000 sectors * 512 / 2s = 1_024_000 B/s read; +2000 * 512 / 2s = 512_000 B/s write.
        assert!((sda.read_bytes_per_sec.unwrap() - 1_024_000.0).abs() < 1.0);
        assert!((sda.write_bytes_per_sec.unwrap() - 512_000.0).abs() < 1.0);
        // io_time_ms +1000ms over 2000ms => 50% busy
        assert!((sda.busy_percent.unwrap() - 50.0).abs() < 0.1);
        assert!(sda.active);

        // nvme0n1 read counter decreased (reset) => None instead of bogus spike.
        let nvme = rates2
            .iter()
            .find(|d| d.device == "nvme0n1")
            .expect("nvme0n1");
        assert_eq!(nvme.read_bytes_per_sec, None);

        // Trend series preserves disk I/O read/write B/s and gaps.
        sampler.record_gap(14_000);
        let s3 = parse_extended_resource_sample(t2, 16_000).expect("s3");
        let snap3 = sampler.record_extended_sample(s3);
        assert!(
            snap3
                .cpu_cores
                .data()
                .unwrap()
                .iter()
                .all(|c| c.usage_percent.is_none()),
            "gap must clear per-core baseline"
        );
        assert!(
            snap3
                .disk_io
                .data()
                .unwrap()
                .iter()
                .all(|d| d.read_bytes_per_sec.is_none()),
            "gap must clear disk I/O baseline"
        );
        let (read_series, _) = sampler.disk_io_series("sda", MonitorTimeWindow::OneMinute);
        assert_eq!(read_series.len(), 4);
        assert_eq!(read_series[0].1, None);
        assert!(read_series[1].1.is_some());
        assert_eq!(read_series[2], (14_000, None));
        assert_eq!(read_series[3], (16_000, None));

        // Missing cpuN and DISKSTATS degrade per module while base succeeds.
        let minimal = "---SL:HOST---\nminimal\n---SL:STAT---\ncpu 10 0 10 80\n---SL:END---\n";
        let ext_min = parse_extended_resource_sample(minimal, 1_000).expect("minimal");
        assert!(ext_min.cpu_cores.is_unavailable());
        assert!(ext_min.disk_io.is_unavailable());
    }

    #[test]
    fn process_tree_builder_handles_hierarchy_search_ancestors_and_cycles() {
        let mk = |pid: u32, ppid: Option<u32>, cmd: &str| ProcessEntry {
            pid,
            ppid,
            user: "ops".to_owned(),
            state: "S".to_owned(),
            cpu_percent: None,
            mem_percent: None,
            rss_kib: None,
            elapsed: None,
            command: cmd.to_owned(),
            command_line: cmd.to_owned(),
        };
        let entries = vec![
            mk(1, Some(0), "systemd"),
            mk(100, Some(1), "nginx-master"),
            mk(101, Some(100), "nginx-worker"),
            mk(200, Some(1), "sshd"),
            mk(300, Some(301), "cycle-a"),
            mk(301, Some(300), "cycle-b"),
            mk(400, Some(400), "self-parent"),
        ];

        let full = build_process_tree(&entries, None);
        assert_eq!(full.len(), entries.len());
        assert_eq!(full[0].pid, 1);
        assert_eq!(full[0].depth, 0);
        assert!(full[0].has_children);
        assert_eq!(full[1].pid, 100);
        assert_eq!(full[1].depth, 1);
        assert_eq!(full[2].pid, 101);
        assert_eq!(full[2].depth, 2);
        assert!(!full[2].has_children);
        assert_eq!(full[3].pid, 200);
        assert_eq!(full[3].depth, 1);

        // Filtering for pid 101 retains ancestors 1 -> 100 -> 101, excluding unrelated 200/300/400.
        let matched: HashSet<u32> = [101].into_iter().collect();
        let filtered = build_process_tree(&entries, Some(&matched));
        let pids: Vec<(u32, usize, bool)> = filtered
            .iter()
            .map(|r| (r.pid, r.depth, r.is_direct_match))
            .collect();
        assert_eq!(pids, vec![(1, 0, false), (100, 1, false), (101, 2, true)]);
    }

    #[test]
    fn listening_port_parsers_cover_ss_netstat_windows_lsof_and_unavailable() {
        let ss_out = "\
---SL:PORTS-SS---
Netid State  Recv-Q Send-Q Local Address:Port   Peer Address:Port Process
tcp   LISTEN 0      4096   0.0.0.0:22           0.0.0.0:*         users:((\"sshd\",pid=812,fd=3))
tcp   LISTEN 0      511    [::]:80              [::]:*            users:((\"nginx\",pid=421,fd=6))
tcp   LISTEN 0      128    127.0.0.1:5432       0.0.0.0:*
udp   UNCONN 0      0      127.0.0.53%lo:53     0.0.0.0:*         users:((\"systemd-resolve\",pid=511,fd=12))
---SL:END---
";
        let status = parse_ports_probe_output(ss_out);
        let ports = status.data().expect("ss parsed");
        assert_eq!(ports.len(), 4);
        assert_eq!(ports[0].local_port, 22);
        assert_eq!(ports[0].protocol, SocketProtocol::Tcp);
        assert_eq!(ports[0].pid, Some(812));
        assert_eq!(ports[0].process_name.as_deref(), Some("sshd"));
        assert_eq!(ports[0].forward_target_host(), "127.0.0.1");

        assert_eq!(ports[1].local_port, 53);
        assert_eq!(ports[1].local_address, "127.0.0.53");
        assert_eq!(ports[1].protocol, SocketProtocol::Udp);
        assert_eq!(ports[1].forward_target_host(), "127.0.0.53");

        assert_eq!(ports[2].local_port, 80);
        assert_eq!(ports[2].protocol, SocketProtocol::Tcp6);
        assert_eq!(ports[2].local_address, "::");
        assert_eq!(ports[2].forward_target_host(), "127.0.0.1");

        assert_eq!(ports[3].local_port, 5432);
        assert_eq!(ports[3].pid, None);

        let netstat_out = "\
---SL:PORTS-NETSTAT---
Active Internet connections (only servers)
Proto Recv-Q Send-Q Local Address           Foreign Address         State       PID/Program name
tcp        0      0 0.0.0.0:22              0.0.0.0:*               LISTEN      812/sshd: /usr/sbin
tcp6       0      0 :::443                  :::*                    LISTEN      -
udp        0      0 0.0.0.0:5353            0.0.0.0:*                           511/avahi-daemon
---SL:END---
";
        let ns_ports = parse_ports_probe_output(netstat_out)
            .data()
            .expect("netstat parsed")
            .clone();
        assert_eq!(ns_ports.len(), 3);
        assert_eq!(ns_ports[0].local_port, 22);
        assert_eq!(ns_ports[0].process_name.as_deref(), Some("sshd"));
        assert_eq!(ns_ports[1].local_port, 443);
        assert_eq!(ns_ports[1].protocol, SocketProtocol::Tcp6);
        assert_eq!(ns_ports[2].local_port, 5353);
        assert_eq!(ns_ports[2].protocol, SocketProtocol::Udp);
        assert_eq!(ns_ports[2].pid, Some(511));

        let win_out = "\
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1448
  TCP    127.0.0.1:7890         127.0.0.1:49577        ESTABLISHED     26968
  TCP    [::1]:8080             [::]:0                 LISTENING       5500
  UDP    0.0.0.0:5353           *:*                                    2340
";
        let win_ports = parse_windows_netstat_ports(win_out);
        assert_eq!(win_ports.len(), 3);
        assert_eq!(win_ports[0].local_port, 135);
        assert_eq!(win_ports[0].state, "LISTEN");
        assert_eq!(win_ports[1].local_port, 5353);
        assert_eq!(win_ports[1].protocol, SocketProtocol::Udp);
        assert_eq!(win_ports[2].local_port, 8080);
        assert_eq!(win_ports[2].protocol, SocketProtocol::Tcp6);

        let lsof_out = "\
COMMAND   PID   USER   FD   TYPE DEVICE SIZE/OFF NODE NAME
nginx     421   root    6u  IPv4 0x1234      0t0  TCP *:80 (LISTEN)
postgres 1201   ops     5u  IPv6 0x2345      0t0  TCP [::1]:5432 (LISTEN)
mDNSRespo 300 _mdns     8u  IPv4 0x3456      0t0  UDP *:5353
curl      999   ops     9u  IPv4 0x4567      0t0  UDP 127.0.0.1:50000->1.1.1.1:53
";
        let lsof_ports = parse_lsof_ports(lsof_out);
        assert_eq!(lsof_ports.len(), 3);
        assert_eq!(lsof_ports[0].local_port, 80);
        assert_eq!(lsof_ports[0].local_address, "0.0.0.0");
        assert_eq!(lsof_ports[1].local_port, 5353);
        assert_eq!(lsof_ports[2].local_port, 5432);
        assert_eq!(lsof_ports[2].protocol, SocketProtocol::Tcp6);

        let unsupported = parse_ports_probe_output("---SL:PORTS-UNSUPPORTED---\n---SL:END---\n");
        assert!(unsupported.is_unavailable());
    }

    #[test]
    fn container_structured_ports_stats_and_mounts_parse_cleanly() {
        let mappings = parse_container_ports(
            "0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 127.0.0.1:5432->5432/tcp, 8000-8001->9000-9001/udp, 443/tcp",
        );
        assert_eq!(mappings.len(), 6);
        assert_eq!(
            mappings[0].forward_target(),
            Some(("127.0.0.1".to_owned(), 8080))
        );
        assert_eq!(
            mappings[1].forward_target(),
            Some(("127.0.0.1".to_owned(), 8080))
        );
        assert_eq!(
            mappings[2].forward_target(),
            Some(("127.0.0.1".to_owned(), 5432))
        );
        // UDP is not TCP-forwardable.
        assert_eq!(mappings[3].host_port, Some(8000));
        assert_eq!(mappings[3].container_port, 9000);
        assert_eq!(mappings[3].forward_target(), None);
        assert_eq!(mappings[4].host_port, Some(8001));
        assert_eq!(mappings[4].container_port, 9001);
        // Exposed-only port has no host_port.
        assert!(!mappings[5].is_published());
        assert_eq!(mappings[5].container_port, 443);
        assert_eq!(mappings[5].forward_target(), None);

        let stats_raw = r#"{"ID":"a1b2c3d4e5f6","Name":"/api","CPUPerc":"12.34%","MemUsage":"256MiB / 2GiB","MemPerc":"12.50%","NetIO":"1.5MB / 500kB","BlockIO":"4MiB / 8MiB","PIDs":"22"}
{"ID":"deadbeef0000","Name":"paused","CPUPerc":"--","MemUsage":"-- / --","MemPerc":"--","NetIO":"0B / 0B","BlockIO":"0B / 0B","PIDs":"--"}"#;
        let stats = parse_container_stats(stats_raw).expect("stats");
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].name, "api");
        assert_eq!(stats[0].cpu_percent, Some(12.34));
        assert_eq!(stats[0].mem_used_bytes, Some(256 * 1024 * 1024));
        assert_eq!(stats[0].mem_limit_bytes, Some(2 * 1024 * 1024 * 1024));
        assert_eq!(stats[0].net_io_bytes, Some((1_500_000, 500_000)));
        assert_eq!(stats[0].pids, Some(22));
        assert_eq!(stats[1].cpu_percent, None);
        assert_eq!(stats[1].mem_used_bytes, None);
        assert_eq!(stats[1].pids, None);

        let mounts_raw = "a1b2c3d4e5f67890\t[{\"Type\":\"volume\",\"Source\":\"pgdata\",\"Destination\":\"/var/lib/postgresql/data\",\"RW\":true},{\"Type\":\"bind\",\"Source\":\"/etc/ssl\",\"Destination\":\"/certs\",\"RW\":false}]\n";
        let mounts = parse_container_mounts(mounts_raw).expect("mounts");
        let details = ContainerRuntimeDetails {
            stats: MonitorModuleStatus::Available(stats),
            mounts: MonitorModuleStatus::Available(mounts),
        };
        assert_eq!(
            details
                .stats_for("a1b2c3d4e5f67890")
                .map(|s| s.name.as_str()),
            Some("api")
        );
        let api_mounts = details.mounts_for("a1b2c3d4e5f6").expect("prefix match");
        assert_eq!(api_mounts.len(), 2);
        assert_eq!(api_mounts[0].read_only, Some(false));
        assert_eq!(api_mounts[1].read_only, Some(true));

        assert!(matches!(
            container_inspect_mounts_command(
                ContainerEngine::Docker,
                ContainerPrivilege::CurrentUser,
                &["bad; id"]
            ),
            Err(MonitorError::InvalidArgument(_))
        ));
    }

    #[test]
    fn service_parsers_handle_systemd_launchd_windows_scm_and_degraded_hosts() {
        let systemd_probe = "\
---SL:SVC-SYSTEMD---
nginx.service loaded active running A high performance web server
postgresql@16.service loaded active exited PostgreSQL Cluster 16
● broken.service loaded failed failed Broken worker
---SL:END---
";
        let svc_status = parse_services_probe_output(systemd_probe, "");
        let overview = svc_status.data().expect("systemd available");
        assert_eq!(overview.manager, ServiceManagerKind::Systemd);
        assert_eq!(overview.services.len(), 3);
        assert_eq!(overview.services[0].state, ServiceState::Active);
        assert_eq!(overview.services[0].sub_state, "running");
        assert_eq!(overview.services[2].name, "broken.service");
        assert_eq!(overview.services[2].state, ServiceState::Failed);

        assert!(
            parse_services_probe_output("---SL:SVC-NO-PID1---\n---SL:END---\n", "")
                .is_unavailable()
        );
        assert!(
            parse_services_probe_output("---SL:SVC-UNSUPPORTED---\n---SL:END---\n", "")
                .is_unavailable()
        );
        assert!(
            parse_services_probe_output(
                "---SL:SVC-SYSTEMD---\n---SL:SVC-ERR---\n---SL:END---\n",
                "Failed to list units: Access denied"
            )
            .is_unavailable()
        );

        let launchctl = "\
PID\tStatus\tLabel
421\t0\tcom.apple.WindowServer
-\t0\tcom.apple.Spotlight
-\t78\tcom.example.broken
";
        let mac_svcs = parse_launchctl_list(launchctl);
        assert_eq!(mac_svcs.len(), 3);
        assert_eq!(mac_svcs[0].name, "com.apple.Spotlight");
        assert_eq!(mac_svcs[0].state, ServiceState::Inactive);
        assert_eq!(mac_svcs[1].name, "com.apple.WindowServer");
        assert_eq!(mac_svcs[1].state, ServiceState::Active);
        assert_eq!(mac_svcs[1].pid, Some(421));
        assert_eq!(mac_svcs[2].name, "com.example.broken");
        assert_eq!(mac_svcs[2].state, ServiceState::Failed);

        let sc_out = "\
SERVICE_NAME: Spooler
DISPLAY_NAME: Print Spooler
        TYPE               : 110  WIN32_OWN_PROCESS
        STATE              : 4  RUNNING

SERVICE_NAME: ALG
DISPLAY_NAME: Application Layer Gateway Service
        状态               : 1  STOPPED
";
        let win_svcs = parse_windows_sc_query(sc_out);
        assert_eq!(win_svcs.len(), 2);
        assert_eq!(win_svcs[0].name, "Spooler");
        assert_eq!(win_svcs[0].state, ServiceState::Active);
        assert_eq!(win_svcs[1].name, "ALG");
        assert_eq!(win_svcs[1].state, ServiceState::Inactive);

        assert_eq!(
            service_logs_command("nginx.service", 100, true).unwrap(),
            "journalctl -u 'nginx.service' -n 100 --no-pager -f"
        );
        assert_eq!(
            service_logs_args("nginx.service", 50, false).unwrap(),
            vec!["-u", "nginx.service", "-n", "50", "--no-pager"]
        );
        assert!(matches!(
            service_logs_command("nginx; rm -rf /", 50, false),
            Err(MonitorError::InvalidArgument(_))
        ));
        assert!(matches!(
            service_logs_args("--all", 50, false),
            Err(MonitorError::InvalidArgument(_))
        ));
    }

    #[test]
    fn services_probe_preserves_systemctl_stderr_and_ports_probe_falls_through_on_failure() {
        // P1: `SERVICES_PROBE_COMMAND` must not discard `systemctl` stderr so permission /
        // non-systemd diagnostics reach `parse_services_probe_output`.
        let svc_invocation = SERVICES_PROBE_COMMAND
            .split("systemctl list-units")
            .nth(1)
            .expect("systemctl list-units present");
        let before_fallback = svc_invocation
            .split("||")
            .next()
            .expect("before || fallback");
        assert!(
            !before_fallback.contains("2>/dev/null"),
            "SERVICES_PROBE_COMMAND must not discard systemctl stderr: {SERVICES_PROBE_COMMAND}"
        );

        // P1: `PORTS_PROBE_COMMAND` must check exit status before printing section markers,
        // never mask failure with `|| true`, fall through `ss -> netstat -> lsof`, and emit
        // `PORTS-ERR` when installed tools fail.
        assert!(
            !PORTS_PROBE_COMMAND.contains("|| true"),
            "PORTS_PROBE_COMMAND must not mask tool failures with `|| true`"
        );
        assert!(
            !PORTS_PROBE_COMMAND.contains("elif command -v"),
            "PORTS_PROBE_COMMAND must use independent `if` blocks so failing ss/netstat falls through"
        );
        assert!(PORTS_PROBE_COMMAND.contains("---SL:PORTS-ERR---"));
        assert!(PORTS_PROBE_COMMAND.contains("---SL:PORTS-UNSUPPORTED---"));
        let ss_check = PORTS_PROBE_COMMAND
            .find("OUT=$(LC_ALL=C ss -tulnp")
            .unwrap();
        let ss_marker = PORTS_PROBE_COMMAND.find("---SL:PORTS-SS---").unwrap();
        assert!(
            ss_check < ss_marker,
            "ss exit status must be checked before emitting ---SL:PORTS-SS---"
        );
        let ns_check = PORTS_PROBE_COMMAND
            .find("OUT=$(LC_ALL=C netstat -tulnp")
            .unwrap();
        let ns_marker = PORTS_PROBE_COMMAND.find("---SL:PORTS-NETSTAT---").unwrap();
        assert!(
            ns_check < ns_marker,
            "netstat exit status must be checked before emitting ---SL:PORTS-NETSTAT---"
        );
        // Final fallback invocations of each tool must preserve stderr so permission /
        // operation-not-permitted diagnostics reach `parse_ports_probe_output_with_stderr`.
        for fallback in [
            "OUT=$(LC_ALL=C ss -tuln)",
            "OUT=$(LC_ALL=C netstat -tuln)",
            "OUT=$(LC_ALL=C lsof -nP -iTCP -sTCP:LISTEN -iUDP)",
        ] {
            assert!(
                PORTS_PROBE_COMMAND.contains(fallback),
                "PORTS_PROBE_COMMAND must keep stderr intact on `{fallback}`: {PORTS_PROBE_COMMAND}"
            );
        }
        assert!(
            !PORTS_PROBE_COMMAND.contains("ss -tuln 2>/dev/null")
                && !PORTS_PROBE_COMMAND.contains("netstat -tuln 2>/dev/null")
                && !PORTS_PROBE_COMMAND.contains("lsof -nP -iTCP -sTCP:LISTEN -iUDP 2>/dev/null"),
            "PORTS_PROBE_COMMAND must not discard stderr on final fallback invocations"
        );

        // `PORTS-ERR` maps to Error (or Unavailable on permission denial), never Available([]).
        let err_status = parse_ports_probe_output("---SL:PORTS-ERR---\n---SL:END---\n");
        assert!(matches!(err_status, MonitorModuleStatus::Error { .. }));

        let perm_status = parse_ports_probe_output_with_stderr(
            "---SL:PORTS-ERR---\n---SL:END---\n",
            "ss: Operation not permitted\n",
        );
        assert!(perm_status.is_unavailable());
        assert!(
            perm_status
                .reason()
                .is_some_and(|r| r.contains("Operation not permitted"))
        );

        // A genuinely empty successful section still parses as Available([]).
        let empty_ok = parse_ports_probe_output("---SL:PORTS-SS---\n---SL:END---\n");
        assert_eq!(empty_ok, MonitorModuleStatus::Available(Vec::new()));
    }

    #[test]
    fn ss_parser_handles_iproute2_scoped_ipv6_addresses() {
        let ss_scoped = "\
Netid State  Recv-Q Send-Q Local Address:Port   Peer Address:Port Process
udp   UNCONN 0      0      [fe80::1]%eth0:53    [::]:*            users:((\"dnsmasq\",pid=601,fd=4))
tcp   LISTEN 0      128    [::]%vrf0:22         [::]%vrf0:*       users:((\"sshd\",pid=702,fd=3))
udp   UNCONN 0      0      [fe80::2%enp1s0]:5353 [::]:*
";
        let ports = parse_ss_ports(ss_scoped);
        assert_eq!(ports.len(), 3);

        assert_eq!(ports[0].local_port, 22);
        assert_eq!(ports[0].protocol, SocketProtocol::Tcp6);
        assert_eq!(ports[0].local_address, "::");
        assert_eq!(ports[0].pid, Some(702));
        assert_eq!(ports[0].process_name.as_deref(), Some("sshd"));
        assert_eq!(ports[0].forward_target_host(), "127.0.0.1");

        assert_eq!(ports[1].local_port, 53);
        assert_eq!(ports[1].protocol, SocketProtocol::Udp6);
        assert_eq!(ports[1].local_address, "fe80::1");
        assert_eq!(ports[1].pid, Some(601));
        assert_eq!(ports[1].process_name.as_deref(), Some("dnsmasq"));

        assert_eq!(ports[2].local_port, 5353);
        assert_eq!(ports[2].protocol, SocketProtocol::Udp6);
        assert_eq!(ports[2].local_address, "fe80::2");
    }

    #[test]
    fn service_action_builders_validate_quote_and_classify_permissions() {
        assert_eq!(
            service_action_command(
                "nginx.service",
                ServiceAction::Restart,
                ServicePrivilege::CurrentUser,
            )
            .unwrap(),
            "LC_ALL=C systemctl restart 'nginx.service'"
        );
        assert_eq!(
            service_action_command(
                "postgresql@16-main.service",
                ServiceAction::Reload,
                ServicePrivilege::Sudo,
            )
            .unwrap(),
            "LC_ALL=C sudo -n systemctl reload 'postgresql@16-main.service'"
        );
        for bad in ["", "-nginx", "nginx; rm -rf /", "foo bar", "a\nb"] {
            assert!(
                matches!(
                    service_action_command(
                        bad,
                        ServiceAction::Start,
                        ServicePrivilege::CurrentUser
                    ),
                    Err(MonitorError::InvalidArgument(_))
                ),
                "must reject invalid unit: {bad:?}"
            );
            assert!(
                matches!(
                    service_action_args(ServiceManagerKind::Systemd, bad, ServiceAction::Stop),
                    Err(MonitorError::InvalidArgument(_))
                ),
                "must reject invalid unit in argv builder: {bad:?}"
            );
        }

        assert_eq!(
            service_action_args(
                ServiceManagerKind::Systemd,
                "nginx.service",
                ServiceAction::Reload
            )
            .unwrap(),
            vec![vec!["reload".to_owned(), "nginx.service".to_owned()]]
        );
        assert_eq!(
            service_action_args(
                ServiceManagerKind::WindowsScm,
                "Spooler",
                ServiceAction::Restart
            )
            .unwrap(),
            vec![
                vec!["stop".to_owned(), "Spooler".to_owned()],
                vec!["start".to_owned(), "Spooler".to_owned()]
            ]
        );
        assert!(matches!(
            service_action_args(
                ServiceManagerKind::WindowsScm,
                "Spooler",
                ServiceAction::Reload
            ),
            Err(MonitorError::Unsupported(_))
        ));
        assert!(matches!(
            service_action_args(
                ServiceManagerKind::Launchd,
                "com.example.agent",
                ServiceAction::Reload
            ),
            Err(MonitorError::Unsupported(_))
        ));

        let perm = classify_service_action_error(
            ServiceManagerKind::Systemd,
            ServiceAction::Restart,
            "nginx.service",
            ServicePrivilege::CurrentUser,
            "Failed to restart nginx.service: Interactive authentication required.",
            "",
        );
        assert!(
            perm.to_string()
                .to_ascii_lowercase()
                .contains("permission denied"),
            "expected permission diagnostic, got: {perm}"
        );
    }
}
