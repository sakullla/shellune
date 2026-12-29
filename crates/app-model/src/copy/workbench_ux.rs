//! Unified bilingual copy for the IDE-style adaptive workbench redesign (R1–R10).
//!
//! Centralizes strings for adaptive interface density (R1), unified left workbench
//! sidebar & quick host tree (R2), concurrent right dock & bottom drawer (R3),
//! terminal workspace polish & padding (R4), AI mentions/context meter (R5),
//! execution plan & multi-file Diff review (R6), external MCP client (R7),
//! interactive monitor charts & telemetry pill (R8), extended zero-invasive
//! monitor diagnostics (R9), and cross-module monitor linkage (R10).

use super::Locale;

locale_table! {
    /// Bilingual UI copy for the R1–R10 workbench redesign.
    WorkbenchUxStrings, ENGLISH_WORKBENCH_UX, CHINESE_WORKBENCH_UX {
        // The headings of the settings cards
        settings_colors: "Colors", "配色";
        settings_display: "Language and display", "语言与显示";
        settings_tab_marks: "Tab marks", "标签页标记";
        settings_system_notices: "System notifications", "系统通知";
        settings_hosts: "Hosts", "主机";
        settings_backup: "Backup", "备份";
        settings_about: "About", "关于";
        settings_monitor_panel: "Panel", "监控面板";
        settings_monitor_tabs: "Tabs", "显示的标签页";
        settings_sync_server: "WebDAV server", "WebDAV 服务器";
        settings_sync_options: "Sync and encryption", "同步与加密";
        settings_tool_policy: "What tools may do", "工具可以做什么";
        settings_mcp_server: "Server", "服务状态";
        settings_mcp_client: "Connect a client", "接入客户端";
        settings_ext_mcp_servers: "Servers", "已添加的服务";
        shortcuts_action: "Action", "动作";
        shortcuts_key: "Shortcut", "快捷键";
        shortcuts_changed: "Changed", "仅已修改";
        shortcuts_clear: "Clear filters", "清除筛选";
        line_height_less: "Tighter lines", "减小行高";
        line_height_more: "Looser lines", "增大行高";
        shortcuts_matches: "{count} action(s)", "{count} 个动作";
        shortcuts_reset_title: "Restore all shortcuts?", "恢复全部默认快捷键？";
        shortcuts_reset_body: "This will reset {count} action(s) across all scopes, including unbound actions and those hidden by the current filters.", "将恢复全部范围内的 {count} 个已修改动作，包括已解除绑定和被当前筛选条件隐藏的动作。";
        shortcuts_collision: "{key} is already assigned to {action}. Your existing shortcut is unchanged.", "{key} 已分配给「{action}」，当前绑定保持不变。";
        shortcuts_find_owner: "Show conflicting action", "定位冲突动作";
        shortcuts_current: "Current", "当前绑定";
        shortcuts_default: "Default", "默认绑定";
        shortcuts_reassign_hint: "A new shortcut replaces all current bindings for this action.", "新组合键将替换此动作的所有当前绑定。";
        // R1: Adaptive screen density & independent text scale
        density_label: "Interface density", "界面密度";
        density_hint: "Controls bar height, row height, padding, and corner radii independently of text size.", "独立于文字大小，控制顶底栏高度、列表行高、留白与圆角比例。";
        density_auto: "Auto", "自动";
        density_auto_resolved: "Auto ({resolved})", "自动（{resolved}）";
        density_compact: "Compact", "紧凑";
        density_regular: "Regular", "标准";
        density_comfortable: "Comfortable", "宽松";
        theme_preset_label: "Theme preset", "联动主题预设";
        theme_preset_hint: "Coordinates window chrome, panels, syntax highlighting, and terminals when terminal scheme is set to Follow app.", "统一协调窗体壳层、面板、代码高亮与终端配色（终端配色设为跟随应用时自动联动）。";
        theme_preset_default: "Default", "默认";
        theme_preset_obsidian: "Obsidian", "曜石黑";
        theme_preset_warm_paper: "Warm Paper", "暖纸白";
        theme_preset_tokyo_night: "Tokyo Night", "东京夜";
        theme_preset_catppuccin_mocha: "Catppuccin Mocha", "摩卡深";
        theme_preset_catppuccin_latte: "Catppuccin Latte", "拿铁浅";
        theme_preset_adaptive: "Adaptive", "自适应";
        theme_preset_fallback_title: "Unknown theme preset reset to Default", "未知主题预设已回退为默认主题";
        theme_preset_fallback_detail: "Saved theme preset \"{id}\" is not recognized by this build. Default theme is active; pick any preset in Appearance to save a new choice.", "此版本无法识别已保存的主题预设“{id}”，已自动回退为默认主题；可在外观设置中重新选择并保存。";

        // R2: Unified collapsible left workbench sidebar & quick host tree
        sidebar_toggle_tooltip: "Toggle workbench sidebar", "切换左侧工作台栏";
        sidebar_expand: "Expand sidebar", "展开左侧栏";
        sidebar_collapse_rail: "Collapse to icon rail", "折叠为图标栏";
        sidebar_hide: "Hide sidebar", "隐藏左侧栏";
        nav_workspace_label: "Workspace", "工作区";
        nav_logs_label: "Session logs", "会话日志";
        nav_logs_summary: "Browse and search recorded terminal session logs", "浏览与搜索已录制的终端会话日志";
        sidebar_hosts_title: "Quick hosts", "快速主机";
        sidebar_quick_search_placeholder: "Filter hosts or type user@host[:port]…", "搜索主机或输入 user@host[:port]…";
        sidebar_favorites_group: "Favorites", "收藏";
        sidebar_ungrouped_group: "Ungrouped", "未分组";
        sidebar_direct_connect: "Connect to {target}", "直连 {target}";
        sidebar_direct_connect_hint: "Enter: open · Shift: split right · Alt: split down", "回车打开 · Shift 右分屏 · Alt 下分屏";
        sidebar_recent_group: "Recent", "最近连接";
        sidebar_local_shells_group: "Local shells", "本地 Shell";
        sidebar_all_hosts_group: "Saved hosts", "已保存主机";
        sidebar_empty_hosts: "No saved hosts yet", "暂无已保存主机";
        sidebar_vault_locked_hint: "Vault is locked. Unlock to use stored credentials.", "保险库已锁定，解锁后可使用保存的凭据。";
        sidebar_open_tab: "Open in new tab", "在新标签中打开";
        sidebar_open_split: "Open in split pane", "在分屏中打开";

        // R3: Concurrent multi-panel right dock & collapsible bottom drawer
        right_dock_split_hint: "Side-by-side panels", "双面板并排显示";
        right_dock_stacked_hint: "Stacked panels", "双面板上下分栏";
        right_dock_layout_cycle: "Switch dock layout ({mode})", "切换停靠栏布局（{mode}）";
        right_dock_mode_side_by_side: "Side by side", "并排";
        right_dock_mode_stacked: "Stacked", "上下堆叠";
        right_dock_mode_tabbed: "Tabbed", "单栏页签";
        right_dock_replaced_notice: "{opened} replaced {replaced} in the right dock", "右侧停靠栏已用{opened}替换{replaced}";
        right_dock_close_panel: "Close panel", "关闭面板";
        drawer_toggle_tooltip: "Transfers, port forwarding, command blocks and history", "传输队列、端口转发、命令块与历史";
        drawer_toggle_badge_tip: "Show or hide activity ({count} active)", "展开或收起底部面板（{count} 项进行中）";
        drawer_title: "Workbench drawer", "工作抽屉";
        drawer_tab_transfers: "Transfers", "传输队列";
        drawer_tab_forwards: "Forwards", "端口转发";
        drawer_tab_blocks: "Command blocks", "命令块";
        drawer_tab_history: "Command history", "命令历史";
        drawer_tab_files: "Files", "文件";
        drawer_files_unavailable: "Open an SSH session to browse remote and local files here.", "打开 SSH 会话后可在此浏览远端与本地文件。";
        drawer_maximize: "Expand drawer height", "展开抽屉高度";
        drawer_restore: "Restore drawer height", "恢复抽屉高度";
        drawer_close: "Collapse drawer", "收起抽屉";
        drawer_ssh_required_hint: "Port forwarding is available for active SSH sessions.", "端口转发仅适用于活动中的 SSH 会话。";

        find_pane: "This pane", "当前窗格";
        find_window: "All panes", "全部窗格";
        find_scope: "Switch between this pane and all tabs in this window", "在当前窗格和本窗口所有标签间切换";
        find_window_keys: "↑↓ Select · Enter to jump", "↑↓ 选择 · Enter 定位";
        find_refresh: "Search open tabs again", "重新查找本窗口所有标签";
        find_no_results: "No matches · Enter to refresh", "窗口内无匹配 · Enter 重新查找";
        find_stale: "Match changed · Enter to refresh", "原匹配已失效 · Enter 重新查找";

        // R4: Terminal workspace polish, padding & cross-feature quick actions
        terminal_padding_label: "Terminal padding", "终端内边距";
        terminal_padding_hint: "Controls the breathing room around the terminal grid without changing font size.", "调整终端字符网格四周的留白，不改变终端字号。";
        terminal_padding_compact: "Compact", "紧凑";
        terminal_padding_regular: "Regular", "标准";
        terminal_padding_relaxed: "Relaxed", "宽松";
        terminal_font_refresh: "Refresh fonts", "刷新字体";
        terminal_font_refresh_tooltip: "Rescan installed system fonts", "重新扫描系统已安装字体";
        terminal_bar_split_h: "Split right", "向右分屏";
        terminal_bar_split_v: "Split down", "向下分屏";
        terminal_bar_broadcast: "Broadcast", "广播输入";
        terminal_bar_blocks: "Blocks", "命令块";
        terminal_bar_history: "History", "历史";
        terminal_bar_highlights: "Highlights", "高亮";
        terminal_bar_snippets: "Snippets", "片段";
        terminal_bar_more: "More tools", "更多工具";
        history_ask_ai: "Ask AI to explain or fix", "交给 AI 解释/修复";
        history_save_snippet: "Save as snippet", "保存为片段";
        history_save_note: "Save to note", "写入笔记";
        sftp_attach_to_ai: "Attach to AI chat", "附加到 AI 对话";

        // R5: Built-in AI @file / @monitor / @snippet mentions & context budget
        ai_mention_file: "File", "文件";
        ai_mention_monitor: "Monitor snapshot", "监控快照";
        ai_mention_snippet: "Snippet", "命令片段";
        ai_attach_menu: "Attach context", "附加上下文";
        ai_context_usage: "Context ~{used} / {limit} ({pct}%)", "上下文约 {used} / {limit}（{pct}%）";
        ai_context_usage_warn: "Context nearing limit ({pct}%)", "上下文接近上限（{pct}%）";
        ai_auto_compacted_wire: "Context nearing limit — compacted earlier tool output automatically.", "上下文接近上限，已自动压缩较早的工具输出与历史。";
        ai_slash_compact_desc: "Summarize earlier turns and compact context", "总结较早轮次并压缩上下文";
        ai_context_attached_count: "{count} attached", "已附加 {count} 项";
        ai_file_binary_rejected: "Binary files cannot be attached as text context.", "二进制文件不可作为文本上下文附加。";
        ai_file_truncated_notice: "File truncated to stay within context budget.", "文件已截断以控制上下文占用。";
        ai_file_too_large: "File exceeds the maximum attachment size.", "文件超出允许附加的大小上限。";
        ai_image_pasted_label: "Image", "图片";
        ai_image_too_large: "Image exceeds the 8 MiB attachment limit.", "图片超出 8 MiB 附件大小上限。";
        ai_image_limit_reached: "At most {max} images can be attached per message.", "单条消息最多可附加 {max} 张图片。";
        ai_image_invalid: "Could not decode clipboard image.", "无法解析剪贴板中的图片。";
        ai_monitor_collect: "Open Monitor to collect a snapshot", "打开监控，采集快照";
        ai_monitor_unavailable: "No active monitor data for the current session.", "当前会话暂无可用的监控快照。";
        ai_chip_preview_redacted: "Preview redacted context", "预览脱敏上下文";
        ai_chip_remove: "Remove attachment", "移除附件";

        // R6: Multi-step execution plan & multi-file Diff review
        ai_plan_cancel_remaining: "Cancel remaining", "中止剩余步骤";
        ai_plan_step_pending: "Pending", "待执行";
        ai_plan_step_running: "Running", "执行中";
        ai_plan_step_awaiting: "Awaiting approval", "待审批";
        ai_plan_step_completed: "Completed", "已完成";
        ai_plan_step_skipped: "Skipped", "已跳过";
        ai_plan_step_failed: "Failed", "失败";
        ai_diff_review_title: "Review file changes", "审阅文件变更";
        ai_diff_files_count: "{count} files", "{count} 个文件";
        ai_diff_approve_file: "Include this file", "选择此文件";
        ai_diff_reject_file: "Exclude this file", "取消选择此文件";
        ai_diff_approve_all: "Select all", "全选";
        ai_diff_reject_all: "Clear", "清空选择";
        ai_diff_apply_selected: "Write ({count})", "写入 {count} 项";
        ai_diff_reject_batch: "Reject all", "拒绝全部";
        ai_diff_new_file: "New", "新增";
        ai_diff_no_preview: "No preview", "无法预览";
        ai_diff_keyboard: "↑↓ Preview · Space Select · Tab Move", "↑↓ 预览 · 空格选择 · Tab 切换";
        ai_diff_recheck: "This edit is high risk. Review the final changes before writing.", "修改后存在高风险，请复核最终内容再写入。";
        ai_diff_revoked: "File write access was revoked. Remaining writes were skipped.", "写入权限已撤销，已跳过剩余文件。";
        ai_diff_multi_host: "{count} sessions", "{count} 个会话";
        ai_diff_edit_content: "Edit content", "编辑待写入内容";
        ai_diff_binary_notice: "Binary file change: previewing metadata only.", "二进制文件变更：仅展示元信息。";
        ai_diff_large_notice: "Large file change: diff preview truncated for safety.", "大文件变更：已截断差异预览以保证流畅。";

        // R7: External MCP Client
        ext_mcp_title: "External MCP servers", "外部 MCP 服务";
        ext_mcp_subtitle: "Connect external stdio or Streamable HTTP MCP servers for built-in AI Assistant mode.", "接入外部 stdio 或 Streamable HTTP MCP 服务，供内置 AI 助手模式调用。";
        ext_mcp_add: "Add server", "添加服务";
        ext_mcp_edit: "Edit", "编辑";
        ext_mcp_remove: "Remove", "移除";
        ext_mcp_enable: "Enable", "启用";
        ext_mcp_disable: "Disable", "停用";
        ext_mcp_test: "Test connection", "测试连接";
        ext_mcp_reconnect: "Reconnect", "重连";
        ext_mcp_view_error: "View error", "查看错误";
        ext_mcp_empty: "No external MCP servers configured.", "尚未配置外部 MCP 服务。";
        ext_mcp_transport_stdio: "Local process (stdio)", "本地子进程（stdio）";
        ext_mcp_transport_http: "Streamable HTTP", "流式 HTTP（Streamable HTTP）";
        ext_mcp_status_connected: "Connected", "已连接";
        ext_mcp_status_connecting: "Connecting", "连接中";
        ext_mcp_status_disconnected: "Disconnected", "未连接";
        ext_mcp_status_vault_locked: "Vault locked", "保险库已锁定";
        ext_mcp_status_error: "Error", "异常";
        ext_mcp_vault_locked_detail: "Unlock the Vault to load encrypted credentials and connect automatically.", "解锁保险库后将自动读取加密凭据并重新连接。";
        ext_mcp_tools_count: "{count} tool(s)", "{count} 个工具";
        ext_mcp_policy_label: "Approval policy", "审批策略";
        ext_mcp_policy_ask: "Ask every time", "每次询问";
        ext_mcp_policy_allow: "Allow automatically", "自动允许";
        ext_mcp_policy_deny: "Disabled", "禁用";
        ext_mcp_vault_secret_hint: "Secret values are stored encrypted in the Vault and never shown in logs.", "敏感环境变量与认证凭据加密保存于保险库，不在日志或界面明文显示。";
        ext_mcp_source_server: "External MCP: {server}", "外部 MCP：{server}";

        // R8: Interactive monitor charts & bottom-bar live telemetry pill
        monitor_window_1m: "1m", "1 分钟";
        monitor_window_5m: "5m", "5 分钟";
        monitor_window_15m: "15m", "15 分钟";
        monitor_stat_peak: "Peak", "峰值";
        monitor_stat_avg: "Avg", "均值";
        monitor_hover_time: "Sample at {time}", "采样时间 {time}";
        terminal_input_busy: "Input buffer full. Input was not sent.", "输入缓冲已满，本次输入未发送";
        monitor_pill_toggle_label: "Warn about high usage in the status bar", "在状态栏提示资源偏高";
        monitor_pill_toggle_hint: "While Monitor is closed, keep sampling and show CPU or memory in the terminal status bar once it reaches 90%. Off, nothing is sampled for it.", "监控面板收起时继续采样，CPU 或内存达到 90% 时在终端底栏显示。关闭后不再为此采样。";
        monitor_pill_tooltip: "Open system monitor", "打开系统监控";
        monitor_pill_mem: "MEM", "内存";

        // R9: Zero-invasive core diagnostics
        monitor_per_core_expand: "Per-core CPU", "展开每核 CPU";
        monitor_per_core_collapse: "Hide per-core CPU", "收起每核 CPU";
        monitor_disk_io_read: "Read", "读取";
        monitor_disk_io_write: "Write", "写入";
        monitor_disk_io_label: "Disk I/O", "磁盘 I/O";
        monitor_tab_ports: "Ports", "端口";
        monitor_tab_services: "Services", "服务";
        monitor_process_view_table: "Table", "列表";
        monitor_process_view_tree: "Tree", "进程树";
        monitor_ports_filter_placeholder: "Search address, port, process or PID…", "搜索地址、端口、进程或 PID…";
        monitor_ports_empty: "No listening ports matched", "未匹配到监听端口";
        monitor_ports_unavailable: "Port inspection is unavailable on this target.", "当前目标不支持或无权限采集监听端口。";
        monitor_services_filter_placeholder: "Filter service name, status, or description…", "筛选服务名称、状态或描述…";
        monitor_services_filter_all: "All", "全部";
        monitor_services_filter_active: "Active", "运行中";
        monitor_services_filter_failed: "Failed", "异常";
        monitor_services_empty: "No system services matched", "未匹配到系统服务";
        monitor_services_unavailable: "Service status is unavailable on this target.", "当前目标无可用的系统服务管理器。";
        monitor_services_view_logs: "View logs in terminal", "在终端查看日志";
        monitor_container_stats_label: "Live stats", "实时资源";
        monitor_container_ports_label: "Port mappings", "端口映射";
        monitor_container_mounts_label: "Mounts", "挂载卷";

        // R10: Cross-module monitor linkage
        monitor_open_in_sftp: "Open in SFTP", "在 SFTP 中打开";
        monitor_forward_port: "Forward port", "建立端口转发";
        monitor_ask_ai_process: "Ask AI about process", "让 AI 分析此进程";
        monitor_ask_ai_container: "Ask AI about container", "让 AI 分析此容器";
        monitor_ask_ai_port: "Ask AI about port", "让 AI 分析此端口";
        monitor_ask_ai_service: "Ask AI about service", "让 AI 分析此服务";
        monitor_background_polling_badge: "Sampling in background", "后台持续采样中";

        // R3 redesign: Host Editor tabs, tag chips, and non-destructive Test Connection
        host_tab_general: "Group & Tags", "分组与标签";
        host_tab_auth: "Security", "安全";
        /// The folded optional part of a host form, and how many of its settings are set.
        form_advanced: "Advanced", "高级";
        form_advanced_set: "{count} set", "已设置 {count} 项";
        host_tab_network: "Network & Jump", "网络与跳板";
        host_tab_automation: "Automation", "自动化";
        connection_tab_display_devices: "Display & Devices", "显示与设备";
        connection_tab_display_security: "Display & Security", "显示与安全";
        connection_tab_port_settings: "Port Settings", "串口参数";
        connection_tab_network: "Network", "网络代理";
        tag_chips_add_placeholder: "Add tag…", "添加标签…";
        tag_chips_remove_tip: "Remove tag", "移除标签";
        tag_chips_suggestions: "Existing tags", "已有标签";
        host_test_button: "Test Connection", "测试连接";
        host_test_cancel: "Cancel test", "取消测试";
        host_test_running: "Testing connection…", "正在测试连接…";
        host_test_passed: "Connection test passed", "连接测试通过";
        host_test_failed: "Connection test failed", "连接测试失败";
        host_test_cancelled: "Connection test cancelled", "已取消连接测试";
        // The choices of the RDP, VNC and serial forms
        rdp_certificate_ask: "Ask every time", "每次询问";
        rdp_certificate_reject: "Reject untrusted", "拒绝不受信任的证书";
        vnc_security_automatic: "Server default", "由服务器决定";
        vnc_security_encrypted: "Encrypted only", "仅加密连接";
        serial_parity_none: "None", "无";
        serial_parity_even: "Even", "偶校验";
        serial_parity_odd: "Odd", "奇校验";
        serial_parity_mark: "Mark", "固定为 1";
        serial_parity_space: "Space", "固定为 0";
        serial_flow_none: "None", "无";
        host_test_stage_network: "Network / Proxy", "网络与代理";
        host_test_stage_handshake: "Handshake / Security", "握手与安全校验";
        host_test_stage_auth: "Authentication", "身份认证";
        host_test_status_pending: "Pending", "等待中";
        host_test_status_running: "Checking…", "检测中…";
        host_test_status_ok: "OK", "通过";
        host_test_status_warn: "Attention", "需注意";
        host_test_status_failed: "Failed", "失败";
        host_test_status_skipped: "N/A", "无需";
        host_test_host_key_new: "Host key is not yet trusted ({fingerprint}). Not saved to TrustStore; connect normally to verify and trust.", "主机密钥尚未信任（{fingerprint}）。测试不会写入信任库，请正常连接以核对并信任。";
        host_test_host_key_changed: "Host key changed ({fingerprint}) — possible MITM or host reinstall.", "主机密钥已变更（{fingerprint}）— 可能存在中间人风险或主机重装。";
        host_test_cert_untrusted: "Server certificate is not trusted ({fingerprint}). Not saved to TrustStore.", "服务器证书尚未信任（{fingerprint}），测试不会写入信任库。";
        host_test_cert_changed: "Server certificate changed ({fingerprint}) from the saved pin.", "服务器证书与已保存指纹不符（{fingerprint}）。";
        host_test_auth_missing_password: "Enter a password or unlock the Vault credential before testing.", "测试前请输入密码，或先解锁保险库凭据。";
        host_test_auth_missing_key_file: "Select a private key file before testing.", "测试前请先选择私钥文件。";
        host_test_auth_missing_passphrase: "Enter the private key passphrase before testing.", "测试前请输入私钥口令。";
        host_test_auth_missing_managed_key: "Select a Vault managed key before testing.", "测试前请先选择保险库托管密钥。";
        host_test_auth_vault_locked: "Vault is locked. Unlock the Vault to use this stored credential.", "保险库已锁定，请先解锁以使用已保存的凭据。";
        host_test_auth_vault_missing: "The selected Vault credential is no longer available.", "所选的保险库凭据已不可用。";
        host_test_auth_jump_hop: "Jump host {name}: {reason}", "跳板机 {name}：{reason}";
        host_test_proxy_command_skipped: "ProxyCommand not executed during test: {command}", "测试期间不会执行 ProxyCommand：{command}";
        host_test_fingerprint_unknown: "unknown", "未知";
        host_test_invalid_serial_target: "Invalid serial port configuration", "无效的串口配置";
        host_test_timed_out: "Timed out waiting for response", "等待响应超时";
        host_test_non_destructive_note: "Non-destructive check: does not save changes, trust keys, or run startup commands/scripts.", "非破坏性检测：不会保存修改、写入信任库或执行启动命令与脚本。";

        // R4/R5 redesign: Palette mode prefixes, drag-to-split drop zones, and Command Blocks browser
        palette_mode_all: "All", "全部";
        palette_mode_commands: "Commands", "命令";
        palette_mode_connections: "Hosts & sessions", "主机与会话";
        palette_mode_library: "Snippets & notes", "片段与笔记";
        palette_limited: "Showing {shown} of {total}", "显示 {shown} / {total} 项";
        palette_scope_reset: "Search all categories", "在全部分类中搜索";
        palette_clear_query: "Clear search", "清空搜索";
        palette_quick_ssh: "Temporary SSH", "临时 SSH";
        paste_source: "Broadcast from", "发起会话";
        paste_execute: "Review command", "确认执行命令";
        paste_to_group: "Paste to group", "粘贴到广播组";
        paste_run_group: "Run in group", "在广播组执行";
        paste_one_line: "1 line", "1 行";
        paste_restore: "Restore original", "恢复原文";
        paste_hidden: "Hidden controls can change terminal input. Found {count}, starting with {code}.", "检测到 {count} 个隐藏控制字符，首个为 {code}，可能影响终端输入。";
        paste_clean: "Remove controls", "移除控制字符";
        paste_several: "Line breaks can submit earlier commands, even without a final line break.", "中间的换行仍可能提交前面的命令。";
        paste_bracketed: "Bracketed paste is on. The active program decides how to handle line breaks.", "终端已启用括号粘贴。换行的处理方式由当前程序决定。";
        paste_run_delay: "Runs line by line with a {delay} ms pause between lines.", "确认后逐行执行，每行间隔 {delay} 毫秒。";
        paste_button_hint: "Tab to move · Enter to activate · Esc to cancel", "Tab 切换 · Enter 按下当前按钮 · Esc 取消";
        paste_source_offline: "Line-by-line sending requires an active source. Start again from a connected pane.", "逐行发送需要发起会话保持连接。请从在线窗格重新发起。";
        paste_failed: "Could not send the input. Check the terminal before trying again.", "发送未完成。请先检查终端，再决定是否重试。";
        paste_unsent: "Nothing to send. Type text or restore the original.", "没有可发送的内容，请输入文字或恢复原文。";
        paste_not_live: "No destination is accepting input. Cancel and check the connection.", "当前没有可接收输入的会话，请取消并检查连接。";
        paste_will_run: "Confirmation submits the command to the terminal.", "确认后将向终端发送命令并提交。";
        paste_no_enter: "No extra Enter key will be sent.", "粘贴时不会额外发送回车。";
        quick_address_hint: "Paste user@host:port, an ssh:// address or an SSH command with -p or -l.", "可粘贴 user@host:端口、ssh:// 地址或带 -p、-l 的 SSH 命令。";
        quick_bad_address: "Enter a host name or IP address. Use [IPv6]:port to specify a port.", "请填写主机名或 IP 地址。IPv6 带端口时请使用 [地址]:端口。";
        quick_conflicting_user: "The two user names differ. Remove the name from the address or clear User.", "地址里的用户名与下方不一致，请清空其中一处。";
        quick_conflicting_port: "The ports differ. Remove the port from the address or clear Port.", "地址里的端口与端口栏不一致，请清空其中一处。";
        quick_split_right: "SSH · Split right", "SSH · 向右分屏";
        quick_split_down: "SSH · Split below", "SSH · 向下分屏";
        remote_host_changed: "Server identity has changed", "服务器身份已变化";
        remote_verify_first: "Check the new fingerprint with the server administrator before reconnecting.", "重新连接前，请先向服务器管理员核对新指纹。";
        remote_replace_question: "Remove the saved {algorithm} key for {server}?", "确认移除 {server} 已保存的 {algorithm} 密钥？";
        remote_replace_explain: "Shellune will reconnect and ask you to verify the new key. Other keys stay saved.", "将重新连接并再次询问是否信任新密钥。其他密钥不受影响。";
        remote_replace_confirm: "Remove and reconnect", "移除并重连";
        remote_replace_cancel: "Keep saved key", "保留原密钥";
        remote_review_expired: "The connection or saved key has changed. Review the current record before trying again.", "连接或密钥记录已变化，请重新核对后再试。";
        remote_wait_for_save: "Sync is updating saved data. Wait for it to finish, then review this key again.", "同步正在更新本地记录，请在完成后重新核对密钥。";
        remote_review_stopped: "The key was removed. Reconnect manually to verify this server.", "旧密钥已移除，请手动重连以核验服务器身份。";
        remote_replace_failed: "The saved key could not be removed. Check trusted servers before trying again.", "未能移除原密钥。请在主机信任中检查记录后再试。";
        remote_proxy_help: "This command runs on your computer to reach the server. Check it before continuing.", "此命令将在本机执行以建立连接。请核对内容后再继续。";
        remote_proxy_allow: "Run once", "本次运行";
        remote_details: "Copy diagnostics", "复制诊断信息";
        remote_key_visual: "Visual fingerprint", "可视化指纹";
        remote_x11_toggle: "X11 forwarding", "X11 转发";
        remote_wait_background: "Background", "暂放后台";
        remote_retry_edit: "Edit sign-in", "修改登录方式";
        remote_copy: "Copy {label}", "复制{label}";
        tab_drop_split_left: "Split Left", "向左分屏";
        tab_drop_split_right: "Split Right", "向右分屏";
        tab_drop_split_top: "Split Top", "向上分屏";
        tab_drop_split_bottom: "Split Down", "向下分屏";
        blocks_search: "Search commands and output", "搜索命令或输出";
        blocks_need_terminal: "Open a terminal to inspect its commands and output.", "打开终端后，可在这里查看命令和输出。";
        blocks_waiting: "Waiting for output…", "等待输出…";
        blocks_unknown_command: "Command unavailable", "未记录命令";
        blocks_navigation: "↑ ↓ to browse · Enter to jump", "↑ ↓ 浏览 · 回车定位";
        blocks_gone: "This command is no longer available in the active session.", "当前会话已无法访问这条命令。";
        blocks_filter_all: "All", "全部";
        blocks_filter_running: "Running", "运行中";
        blocks_filter_failed: "Failed", "失败";
        blocks_filter_succeeded: "Succeeded", "成功";
        blocks_filter_empty: "No command blocks match this filter.", "当前筛选条件下没有命令块。";
        blocks_no_output: "(no output)", "（无输出）";
        blocks_output_omitted: "Showing the end of the output only.", "仅保留了末尾的输出。";
        blocks_jump: "Jump", "定位";
        blocks_jump_not_found: "Couldn’t locate this command in terminal history.", "无法在终端回滚记录中定位这条命令。";
        blocks_copy_command: "Copy command", "复制命令";
        blocks_copy_output: "Copy output", "复制输出";
        blocks_copy_both: "Copy both", "复制全部";
        blocks_save_snippet: "Save snippet", "存为片段";
        blocks_save_runbook: "Save runbook", "存为手册";

        // R8 redesign: Port forwards quick actions & terminal bar tunnels pill
        fwd_open_browser: "Open in browser", "在浏览器打开";
        fwd_copy_ssh_l: "Copy ssh -L", "复制 ssh -L";
        fwd_copied_ssh_l: "Copied ssh -L command", "已复制 ssh -L 命令";
        fwd_stop_all_confirm_title: "Stop the selected tunnels on {host} ({count})?", "停止 {host} 的 {count} 条活跃隧道？";
        tab_move_failed: "Couldn’t open the destination window. The tab is still here.", "无法打开目标窗口，标签页已保留在这里。";
        tab_move_forward_conflict: "Check the active tunnels in both windows before moving this tab. The destination has a conflicting rule.", "目标窗口的转发规则有冲突，请核对两边的活动隧道后再移动标签页。";
        fwd_changed: "The tunnel or its connection changed. Check the route and try again.", "隧道或连接已变更，请核对转发路径后重试。";
        fwd_missing_route: "A saved SSH host is missing. Edit the tunnel and choose another host.", "找不到对应的 SSH 主机，请编辑隧道并重新选择主机。";
        fwd_reconnecting: "Reconnecting to {hosts} hosts · {resumed} tunnels on existing connections", "正在重新连接 {hosts} 台主机 · 另有 {resumed} 条隧道使用现有连接";
        fwd_exposure_progress: "Review {step} of {steps} · All {count} tunnels will start after the final confirmation.", "第 {step} / {steps} 项确认 · 全部确认后将启动本批 {count} 条隧道。";
        fwd_continue_review: "Confirm and continue", "确认并继续";
        fwd_confirm_batch: "Confirm and start all", "确认并全部启动";
        fwd_stop_all_confirm_body: "Active connections through these tunnels will be closed.", "通过这些隧道进行的连接将被立即断开。";
        tunnels_pill_single: "1 tunnel", "1 条隧道";
        tunnels_pill_plural: "{count} tunnels", "{count} 条隧道";
        tunnels_pill_tooltip: "Active port forwards — click to open Forwards", "活跃端口转发 — 点击管理端口转发";

        // R8 redesign: AI composer external MCP status, explicit quick-attach, summarize & compact
        ai_ext_mcp_pill_connected: "MCP {servers} · {tools} tools", "MCP {servers} · {tools} 个工具";
        ai_ext_mcp_pill_error: "MCP {errors} error", "MCP {errors} 异常";
        ai_ext_mcp_pill_off: "MCP off", "MCP 已停用";
        ai_ext_mcp_pill_none: "External MCP", "外部 MCP";
        ai_ext_mcp_popover_title: "External MCP tools", "外部 MCP 工具";
        ai_ext_mcp_session_toggle: "Allow external MCP tools in this chat", "允许本对话使用外部 MCP 工具";
        ai_ext_mcp_no_servers: "No external MCP servers enabled. Configure servers in Settings → AI & MCP.", "尚未启用外部 MCP 服务。可在设置 → AI 与 MCP 中配置。";
        ai_ext_mcp_server_toggle_on: "Allow this server in this chat", "允许本对话使用此服务";
        ai_ext_mcp_server_toggle_off: "Mute this server in this chat", "本对话停用此服务";
        ai_quick_attach_no_terminal: "No active terminal with readable output.", "当前没有可附加输出的终端会话。";
        ai_quick_attach_no_error: "No failed command block found in the active terminal.", "当前终端未找到失败的命令块。";
        ai_summarize_compact_btn: "Summarize & compact", "总结并压缩历史";
        ai_summarize_compact_busy: "Summarizing…", "正在生成摘要…";
        ai_summarize_compact_done: "Conversation compacted into a summary.", "已将较早对话总结并压缩。";
        ai_summarize_compact_failed: "Summarization failed — original conversation kept intact: {reason}", "生成摘要失败，已完整保留原始对话：{reason}";
        ai_summarize_compact_prefix: "Compacted conversation summary (earlier turns):", "已压缩的历史对话摘要（较早轮次）：";

        // R8 redesign: Executable Runbooks branding, silent auto-save & compact narrow header
        runbooks_title: "Runbooks", "运维手册";
        runbook_auto_saved: "Auto-saved", "已自动保存";
        runbook_saving_draft: "Saving draft…", "正在自动保存…";
        runbook_draft_local: "Draft (unsaved)", "草稿（未落盘）";
        runbook_draft_reverted: "Reverted to saved version", "已还原为上次保存版本";
        runbook_revert: "Revert", "还原";
        runbook_header_expand: "Details", "展开详情";
        runbook_header_collapse: "Hide details", "收起详情";
        runbook_steps_summary: "{done}/{total} steps", "{done}/{total} 步";

        // R8 redesign: Batch execution queue
        batch_queue_run: "Queue run", "加入队列";
        batch_queued_count: "{count} queued", "排队中 {count}";
        batch_queued_banner: "Another batch run is active. Added to queue (#{pos}).", "当前有批量任务正在运行，已加入队列（第 {pos} 位）。";
        batch_queue_heading: "Queued runs", "待执行队列";
        batch_queue_remove: "Remove", "移除";
        batch_queue_started: "Started queued batch run: {name}", "已开始执行排队任务：{name}";
        batch_multiline_hint: "Multi-line shell scripts are sent verbatim (newlines preserved).", "支持多行 Shell 脚本，换行与结构语义将原样保留执行。";
    }
}

/// Returns the R1–R10 workbench copy table for `locale`.
#[must_use]
pub fn workbench_ux_for(locale: Locale) -> &'static WorkbenchUxStrings {
    match locale {
        Locale::English => &ENGLISH_WORKBENCH_UX,
        Locale::Chinese => &CHINESE_WORKBENCH_UX,
    }
}

/// Returns the R1–R10 workbench copy table for the active window locale.
#[must_use]
pub fn workbench_ux() -> &'static WorkbenchUxStrings {
    workbench_ux_for(Locale::current())
}
