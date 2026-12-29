//! Wording for SSH and local-machine monitoring (R1, R2, R3) and remote desktop audio controls (R8).

use super::Locale;

locale_table! {
    /// Bilingual copy for the monitor panel (SSH hosts and this machine), settings switches, and desktop audio UI.
    MonitorUxStrings, ENGLISH_MONITOR_UX, CHINESE_MONITOR_UX {
        // Side panel & navigation
        side_tab_monitor: "Monitor", "监控";
        panel_title: "Monitor", "监控";
        menu_open_monitor: "Monitor", "监控";
        palette_open_monitor: "Toggle monitor", "打开/关闭监控";
        palette_open_monitor_detail: "Resources, processes and containers of this machine or the SSH host", "本机或 SSH 主机的资源、进程与容器";
        palette_fullscreen: "Monitor in full screen", "全屏监控";
        palette_open_monitor_keywords: "monitor resources cpu memory disk network process kill docker podman container", "监控 资源 进程 容器 负载 内存 磁盘 网卡";

        // Settings → Connections → System monitor
        settings_module_label: "Monitor", "监控";
        settings_module_hint: "On-demand resources, processes, ports, containers, and services panel for SSH and local terminal tabs.", "SSH 与本地终端标签按需展开的资源、进程、端口、容器与服务监控面板。";
        settings_resources_label: "Resources", "资源监控";
        settings_resources_hint: "CPU, memory, swap, disk, and network with their trends.", "CPU、内存、Swap、磁盘与网络及其趋势。";
        settings_processes_label: "Processes", "进程管理";
        settings_processes_hint: "Process list, filtering, sorting, and signals.", "进程列表、筛选、排序与信号发送。";
        settings_ports_label: "Ports", "端口监听";
        settings_ports_hint: "Listening TCP/UDP ports, sockets, and quick forwarding.", "监听中的 TCP/UDP 端口、套接字与快速转发。";
        settings_containers_label: "Containers", "容器管理";
        settings_containers_hint: "Docker and Podman containers, images, networks, and volumes.", "Docker / Podman 容器、镜像、网络与数据卷。";
        settings_services_label: "Services", "系统服务";
        settings_services_hint: "System services status, logs, and confirmed lifecycle actions.", "系统服务状态、日志查看与确认后的启停重启控制。";
        settings_interval_label: "Refresh interval", "刷新间隔";
        settings_interval_hint: "Polling interval while the monitor panel is open (1–60 s).", "监控面板展开时的采样间隔（1–60 秒）。";
        settings_interval_unit: "{secs}s", "{secs} 秒";
        settings_interval_less: "Decrease refresh interval", "缩短刷新间隔";
        settings_interval_more: "Increase refresh interval", "延长刷新间隔";

        // Header, target & status (R1, R3)
        target_local_mac: "This Mac", "本机";
        target_local_pc: "This PC", "本机";
        target_label: "Target", "监控目标";
        status_live: "Live", "实时";
        status_paused: "Paused", "已暂停";
        status_waiting: "Waiting for data", "等待采样";
        status_retrying: "Retrying", "重试中";
        paused_empty: "Sampling is paused. Refresh once or resume to see this view.", "采样已暂停。可单次刷新，或继续自动采样以查看此页。";
        paused_note: "Paused. Showing the last data.", "采样已暂停，显示最后一次的数据。";
        time_range: "Time range", "时间范围";
        interval_seconds: "Interval (s)", "间隔（秒）";
        refresh_once: "Take one sample while paused", "采样一次，保持暂停";
        status_offline: "Offline", "已断开";
        status_stopped: "Stopped · {reason}", "已停止 · {reason}";
        reason_disconnected: "disconnected", "连接已断开";
        reason_errors: "repeated errors", "连续失败";
        reason_unsupported: "not supported", "不支持";
        reason_engine_missing: "no container engine", "未检测到容器引擎";
        reason_daemon: "engine not running", "容器服务未运行";
        reason_permission: "permission denied", "权限不足";
        updated_ago: "Updated {age}", "{age}更新";
        never_updated: "Not updated yet", "尚未更新";
        stale_badge: "Stale", "已过期";
        transient_error_title: "Last refresh failed · retrying ({count}/{max})", "最近一次刷新失败 · 正在重试（{count}/{max}）";
        load_not_applicable: "Not applicable", "不适用";
        high_usage: "High", "偏高";
        cores_unit: "{count} cores", "{count} 核";
        cpu_breakdown: "User {user} · Sys {sys} · I/O {iowait}", "用户 {user} · 系统 {sys} · I/O {iowait}";
        memory_available: "Avail {avail}", "可用 {avail}";
        memory_cached: "Cache {cache}", "缓存 {cache}";
        disk_other_high: "{count} other low on space", "另有 {count} 个挂载点空间不足";
        disk_other_short: "{count} more", "另有 {count} 个";
        diagnose_with_ai: "Diagnose with AI", "AI 诊断";
        diagnose_with_ai_hint: "Add redacted metrics and the top CPU processes to your AI draft.", "将脱敏后的资源摘要和 CPU 占用靠前的进程附到 AI 草稿。";
        diagnose_metrics_hint: "Add redacted metrics to your AI draft. No recent process sample is available.", "将脱敏后的资源摘要附到 AI 草稿。暂无近期进程样本。";
        diagnose_metrics_only_hint: "Add redacted resource metrics to your AI draft.", "将脱敏后的资源摘要附到 AI 草稿。";
        diagnose_metrics_prompt: "Analyze this system resource snapshot. Highlight possible bottlenecks and suggest what to check next.", "请分析这份系统资源快照，指出可能的瓶颈，并给出下一步排查建议。";
        ask_ai: "Ask AI", "问 AI";
        diagnose_host_prompt: "Analyze these system metrics and the processes with the highest CPU usage. Highlight possible bottlenecks and suggest what to check next.", "请结合系统资源指标与 CPU 占用靠前的进程，分析可能的瓶颈，并给出下一步排查建议。";
        diagnose_process_prompt: "Explain what this process is doing, whether its resource usage looks normal, and how to inspect or safely manage it.", "请分析该进程的用途与资源占用是否正常，并给出排查或安全处理建议。";
        process_filter_all: "All", "全部";
        process_filter_running: "Running", "运行中";
        process_filter_high_hint: "Show processes using at least 5% CPU", "仅显示 CPU 占用达到 5% 的进程";
        process_reset: "Clear filters", "清除筛选";
        process_filter_high_cpu: "High CPU", "高 CPU";
        process_running_count: "{count} running", "{count} 运行中";
        process_zombie_count: "{count} zombie", "{count} 僵尸";
        disk_picker: "Mount point", "挂载点";
        net_picker: "Interface", "网卡";

        // Process actions (R2, R3)
        process_cap: "Showing first {shown} of {total} · filter to narrow", "显示前 {shown} / 共 {total}，可用筛选缩小";
        process_name: "Name", "名称";
        process_pid: "PID", "进程号";
        process_cpu: "CPU", "CPU 占用";
        process_mem: "Memory", "内存";
        send_signal: "Send signal", "发送信号";
        end_process: "End process", "结束进程";
        process_ended: "Ended PID {pid}", "已结束 PID {pid}";
        confirm_signal_title: "Send {signal} to {name} (PID {pid})?", "确认向 {name}（PID {pid}）发送 {signal}？";
        confirm_signal_body: "Command: {command}", "命令：{command}";
        confirm_signal_action: "Send {signal}", "发送 {signal}";
        confirm_end_title: "End {name} (PID {pid})?", "确认结束 {name}（PID {pid}）？";
        confirm_end_body: "The process ends immediately without cleanup: {command}", "进程将被立即结束且不做清理：{command}";
        sensitive_warning: "Warning: this is Shellune itself or a system-critical process. Acting on it may close Shellune or destabilize the system.", "警告：这是 Shellune 自身或系统关键进程，操作可能导致 Shellune 退出或系统不稳定。";
        remote_sensitive_warning: "Warning: this is a system-critical process on the remote host. Acting on it may destabilize the host or end this connection.", "警告：这是远端主机的系统关键进程，操作可能导致主机不稳定或连接中断。";

        // Local containers (R2)
        local_engine_missing: "Docker or Podman isn't installed on this machine.", "本机未安装 Docker 或 Podman。";
        local_daemon_unavailable: "{engine} isn't running. Start Docker Desktop or the Podman machine, then retry.", "{engine} 服务未运行。请启动 Docker Desktop 或 Podman 虚拟机后重试。";
        opened_in_new_tab: "Opened in a new local terminal tab", "已在新的本地终端标签中打开";

        // Sub-tabs
        tab_resources: "Resources", "资源";
        tab_processes: "Processes", "进程";
        tab_containers: "Containers", "容器";

        // Toolbar controls
        pause: "Pause", "暂停";
        resume: "Resume", "继续";
        paused_badge: "Paused", "已暂停";
        refresh_failed: "The last refresh failed", "上次刷新失败";
        refresh_now: "Refresh now", "立即刷新";
        retry: "Retry", "重试";
        loading: "Sampling…", "采集中…";
        disconnected_title: "Session disconnected", "会话已断开";
        disconnected_hint: "The last data is kept. Refreshing and actions resume once this session reconnects.", "已保留最后的数据；会话重新连接后恢复刷新与操作。";
        ssh_only_hint: "Monitoring is available for SSH and local terminal tabs.", "监控适用于 SSH 与本地终端标签。";
        polling_stopped_title: "Polling stopped after repeated errors", "连续失败，已停止轮询";
        polling_stopped_hint: "Check the target and click Retry when ready.", "请检查监控目标后点击重试。";
        unsupported_title: "Host does not support this probe", "当前主机不支持此探测";

        // Resources
        section_show: "Show details", "显示详情";
        section_hide: "Hide details", "收起详情";
        disk_low: "Low on space · {free} left", "空间不足 · 仅剩 {free}";
        disk_jump: "Show the fullest mount · {mount} ({usage})", "查看占用最高的其他挂载点 · {mount}（{usage}）";
        disk_available: "{free} free", "可用 {free}";
        host_info: "Host", "主机信息";
        hostname: "Host", "主机名";
        hostname_label: "Host name", "主机名";
        os_label: "OS", "系统";
        kernel_label: "Kernel", "内核";
        arch_label: "Arch", "架构";
        uptime_label: "Uptime", "运行时长";
        load_label: "Load (1/5/15)", "负载（1/5/15）";
        load_short: "load", "负载";
        trend_collecting: "Collecting samples…", "正在采集…";
        trend_missing: "No trend yet", "暂无趋势";
        cpu_warming: "Sampling…", "计算中…";
        memory_label: "Memory", "内存";
        swap_label: "Swap", "交换分区";
        disk_label: "Disk", "磁盘";
        network_label: "Network", "网络";
        net_rx: "RX", "下载";
        net_tx: "TX", "上传";
        net_total: "Total", "累计";
        metric_unavailable: "N/A", "无数据";
        no_disks: "No mounted disks reported", "未采集到磁盘挂载点";
        no_interfaces: "No network interfaces reported", "未采集到网卡数据";

        // Processes tab
        process_filter_placeholder: "Filter PID, user, name, command…", "筛选 PID、用户、名称或命令…";
        sort_mem: "MEM%", "内存%";
        sort_user: "User", "用户";
        sort_rss: "RSS", "常驻";
        sort_pid: "PID", "进程号";
        sort_name: "Name", "名称";
        process_empty: "No matching processes", "无匹配进程";
        process_count: "{shown}/{total} processes", "{shown}/{total} 个进程";
        process_ppid: "PPID", "父 PID";
        process_user: "User", "用户";
        process_state: "State", "状态";
        process_rss: "RSS", "常驻内存";
        process_elapsed: "Elapsed", "运行时长";
        process_cmdline: "Command line", "完整命令行";
        copy_pid: "Copy PID", "复制 PID";
        copy_command: "Copy cmd", "复制命令";
        copied: "Copied", "已复制";
        port_address: "Listening address", "监听地址";
        port_owner: "Process (PID)", "进程 (PID)";
        port_protocol: "Type", "协议";
        port_idle: "No listening ports were reported.", "本次采样没有监听端口。";
        copy_endpoint: "Copy address and port", "复制地址和端口";
        target_changed: "Action canceled. The target changed or is no longer available. Check the latest list and try again.", "操作已取消。目标已变更或不可用，请核对最新列表后重试。";
        signal_sent: "Sent SIG{signal} to PID {pid}", "已向 PID {pid} 发送 SIG{signal}";
        signal_failed: "Failed to signal PID {pid}: {reason}", "向 PID {pid} 发送信号失败：{reason}";
        confirm_kill_title: "Send KILL to {name} (PID {pid})?", "确认向 {name}（PID {pid}）发送 KILL 信号？";
        confirm_kill_body: "This immediately terminates the process without cleanup: {command}", "此操作将强制立即终止进程且不做清理：{command}";
        confirm_kill_action: "Send KILL", "确认 KILL";

        // Services and containers
        state_sleeping: "Sleeping", "休眠";
        state_io_wait: "I/O wait", "等待 I/O";
        state_idle: "Idle", "空闲";
        state_stopped: "Stopped", "已停止";
        state_zombie: "Zombie", "僵尸";
        state_inactive: "Inactive", "未运行";
        state_starting: "Starting", "启动中";
        state_stopping: "Stopping", "停止中";
        state_other: "Other", "其他";
        state_exited: "Exited", "已退出";
        state_dead: "Dead", "已失效";
        state_created: "Created", "已创建";
        state_restarting: "Restarting", "重启中";
        state_removing: "Removing", "删除中";
        service_description: "Description", "说明";
        image_label: "Image", "镜像";
        image_size: "Size", "大小";
        image_created: "Created", "创建时间";
        network_driver: "Driver", "驱动";
        network_scope: "Scope", "范围";
        volume_mountpoint: "Mount point", "挂载位置";
        block_io_label: "Disk I/O", "磁盘读写";

        // Containers tab
        engine_label: "Engine", "容器引擎";
        privilege_label: "Run as", "运行权限";
        engine_auto: "Auto", "自动";
        engine_docker: "Docker", "Docker 引擎";
        engine_podman: "Podman", "Podman 引擎";
        privilege_user: "Current user", "当前用户";
        privilege_user_short: "User", "用户";
        privilege_sudo: "sudo", "sudo 授权";
        privilege_hint: "Privilege applies only to this session and never escalates silently.", "权限选择仅在当前会话生效，不会静默提权。";
        filter_short: "Filter…", "筛选…";
        container_filter_placeholder: "Filter containers, images, networks, volumes…", "搜索容器、镜像、网络或数据卷…";
        sub_containers: "Containers", "容器";
        sub_images: "Images", "镜像";
        sub_networks: "Networks", "网络";
        sub_volumes: "Volumes", "数据卷";
        container_empty: "No matching items", "暂无匹配项";
        container_engine_missing: "No container engine found on this host (Docker / Podman).", "当前主机未检测到 Docker 或 Podman。";
        container_permission_denied: "Permission denied running {engine} as {privilege}. You may switch to sudo explicitly if allowed.", "以「{privilege}」运行 {engine} 权限不足。如具备权限，可手动切换为 sudo 授权。";
        container_daemon_unavailable: "{engine} daemon is not reachable: {detail}", "{engine} 服务不可用：{detail}";
        action_logs: "Logs", "日志";
        action_shell: "Shell", "进 Shell";
        action_start: "Start", "启动";
        action_stop: "Stop", "停止";
        action_restart: "Restart", "重启";
        action_reload: "Reload", "重载";
        action_force_stop: "Kill", "强停";
        action_remove: "Remove", "删除";
        action_done: "{action} succeeded for {target}", "已对 {target} 执行{action}";
        action_failed: "{action} failed for {target}: {reason}", "对 {target} 执行{action}失败：{reason}";
        opened_in_terminal: "Sent command to terminal", "已发送命令到当前终端";
        confirm_service_action_title: "{action} service {name}?", "确认{action}服务 {name}？";
        confirm_service_action_body: "Manager: {manager} · Target: {name}. Changing service state may affect running workloads.", "服务管理器：{manager} · 目标：{name}。变更服务状态可能影响正在运行的服务。";
        confirm_force_stop_title: "Force stop container {name}?", "确认强制停止容器 {name}？";
        confirm_force_stop_body: "Target ID: {id}. Unsaved in-memory state in the container may be lost.", "目标 ID：{id}。强制停止可能导致容器内未落盘数据丢失。";
        confirm_remove_container_title: "Remove container {name}?", "确认删除容器 {name}？";
        confirm_remove_container_body: "Target ID: {id}. This forcibly removes the container.", "目标 ID：{id}。将强制删除该容器。";
        confirm_remove_image_title: "Remove image {name}?", "确认删除镜像 {name}？";
        confirm_remove_image_body: "Target ID: {id}. Containers depending on this image may fail.", "目标 ID：{id}。请确认无运行中容器依赖此镜像。";
        confirm_cancel: "Cancel", "取消";
        confirm_proceed: "Confirm", "确认执行";

        // Desktop audio (R8)
        desktop_audio_field: "Remote audio", "远程音频";
        desktop_audio_hint: "Play remote desktop sound locally (off by default; VNC requires QEMU Audio server support).", "将远端桌面声音输出到本机播放（默认关闭；VNC 需服务端支持 QEMU Audio 扩展）。";
        desktop_audio_playing: "Audio", "播放中";
        desktop_audio_muted: "Muted", "已静音";
        desktop_audio_pending: "Audio…", "音频协商中";
        desktop_audio_unsupported: "No server audio", "服务端不支持";
        desktop_audio_no_device: "No audio device", "本机无设备";
        desktop_audio_tooltip_playing: "Remote audio playing — click to mute", "远端音频播放中 — 点击静音";
        desktop_audio_tooltip_muted: "Remote audio muted — click to unmute", "远端音频已静音 — 点击取消静音";
        desktop_audio_tooltip_pending: "Waiting for remote audio stream — click to mute", "正在等待远端音频流 — 点击静音";
        desktop_audio_tooltip_unsupported: "This VNC server does not support QEMU Audio; video and input continue normally.", "当前 VNC 服务端不支持音频，画面与键鼠操作不受影响。";
        desktop_audio_tooltip_no_device: "Local audio device unavailable ({reason}); degraded to silence.", "本机音频设备不可用（{reason}），已自动静音降级。";
    }
}

/// Heading of the process table's CPU column, the same in both languages. It stands in a
/// narrow fixed column and has to leave room for the sort arrow (R7).
pub const SORT_CPU: &str = "CPU%";

/// Compact language-neutral labels for narrow Monitor container/service control rows (R8).
pub const ENGINE_DOCKER_SHORT: &str = "Docker";
pub const ENGINE_PODMAN_SHORT: &str = "Podman";
pub const PRIVILEGE_SUDO_SHORT: &str = "sudo";

/// Returns the monitor and desktop audio strings for `locale`.
#[must_use]
pub fn monitor_ux_for(locale: Locale) -> &'static MonitorUxStrings {
    match locale {
        Locale::English => &ENGLISH_MONITOR_UX,
        Locale::Chinese => &CHINESE_MONITOR_UX,
    }
}
