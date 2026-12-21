//! Bilingual user-facing copy for T8 features:
//! - Cross-session command history overlay & history suggestion length settings (R5)
//! - Async path completion candidates (R5)
//! - Custom keyword highlight rule management & JSON import/export (R5)
//! - Port forwarding auto-start & live connection/traffic statistics (R6)
//! - Snippet segmented line-by-line send & on-demand favorites quick bar (R6)
//! - Host multi-tags & safe `ssh://` / `ssh` quick connect preview (R6)
//! - Sandboxed unreadable dropped-path warnings

use super::Locale;

locale_table! {
    /// Bilingual strings for T8 terminal & high-frequency operations UX.
    TerminalOpsUxStrings, ENGLISH_TERMINAL_OPS_UX, CHINESE_TERMINAL_OPS_UX {
        // Sandboxed unreadable dropped paths (macOS / OS permission protection)
        drop_permission_denied_title: "Cannot read dropped file", "无法读取拖入的文件";
        drop_permission_denied_detail: "The app that provided this file restricts access (permission denied). Save the file to an accessible folder or copy the image directly instead.", "来源应用限制了该文件的读取权限（拒绝访问）。请先将其另存到可访问目录，或直接复制图片后粘贴。";

        // Cross-session command history overlay (R5)
        history_title: "Command History", "跨会话命令历史";
        history_subtitle: "Local to this computer · never synced or backed up", "仅保存在本机 · 不随云同步或备份外传";
        history_search_placeholder: "Filter commands or hosts…", "搜索命令或主机…";
        history_scope_all: "All hosts", "全部主机";
        history_scope_current: "Current host", "当前主机";
        history_source_all: "All sources", "全部来源";
        history_source_manual: "Manual", "人工";
        history_source_automated: "AI & MCP", "AI 与 MCP";
        history_source_ai: "AI", "AI";
        history_source_mcp: "MCP", "MCP";
        history_empty: "No commands recorded yet. Commands run in terminals, AI, or MCP appear here.", "暂无命令历史。在终端、AI 或 MCP 中执行过的命令会自动记录在此。";
        history_no_match: "No commands match the current filter.", "没有匹配当前筛选条件的命令。";
        history_run: "Run", "立即执行";
        history_clear: "Clear history", "清空历史";
        history_cleared: "Local command history cleared", "已清空本机命令历史";
        history_hints: "Enter inserts into input line · Shift+Enter runs · ↑↓ select · Esc close", "Enter 仅填入输入行 · Shift+Enter 立即执行 · ↑↓ 选择 · Esc 关闭";
        history_local_shell: "Local shell", "本地终端";
        history_open_menu: "Command History…", "跨会话命令历史…";
        history_no_terminal: "Open a live terminal to insert or run a command.", "请先打开活动终端后再填入或执行命令。";
        history_read_problem: "Could not load command-history.json ({reason}). Existing file is preserved read-only and changes stay in memory only.", "无法读取 command-history.json（{reason}）。磁盘原文件将保持只读不覆盖，新记录和清空仅留在内存中。";
        history_retry_read: "Retry reading", "重新读取";
        history_retry_ok: "Local command history reloaded.", "已重新读取本机命令历史。";
        history_retry_failed: "Still could not load command-history.json.", "仍无法读取 command-history.json。";

        // History & completion toggles + length bounds in Terminal Settings (R5)
        settings_command_history_title: "Cross-session command history", "跨会话命令历史";
        settings_command_history_desc: "Record completed commands locally and allow opening the cross-session command history search overlay. Existing local history is kept when turned off.", "在本地记录已执行命令，并启用跨会话命令历史检索浮层。关闭后会停止新记录并隐藏入口，已保存的本地历史不会被删除。";
        settings_inline_history_suggestions_title: "Inline history suggestions", "终端行内历史建议";
        settings_inline_history_suggestions_desc: "Show dim ghost suggestions after the cursor from recent commands in this session, accepted with →.", "在光标后以暗色幽灵文本提示当前会话的历史命令建议，按 → 采纳。";
        settings_path_completion_title: "Async path completion hints", "异步路径补全提示浮层";
        settings_path_completion_desc: "Suggest matching local or remote SFTP file and directory paths while typing commands.", "输入命令路径时自动弹出本地或远程 SFTP 文件与目录补全候选浮层。";
        settings_history_bounds_title: "Inline suggestion command length", "历史补全长度范围";
        settings_history_bounds_desc: "Only commands whose character length falls within this range are offered as inline suggestions. Local to this computer.", "仅将字符数落在此范围内的历史命令用于行内幽灵建议。仅保存在本机。";
        settings_history_min_label: "Minimum length", "最短字符数";
        settings_history_max_label: "Maximum length", "最长字符数";
        settings_history_bounds_invalid: "Enter a valid range (min 1–64, max 16–2048, min ≤ max).", "请输入有效范围（最短 1–64，最长 16–2048，且最短不大于最长）。";
        settings_history_bounds_saved: "History suggestion length range saved", "已保存历史补全长度范围";

        // Async path completion (R5)
        path_complete_heading: "Path suggestions", "路径补全";
        path_complete_truncated: "List truncated (showing partial entries)", "目录条目较多，仅展示部分候选";
        path_complete_hint: "Tab / → accept · ↑↓ select · Esc dismiss", "Tab / → 采纳 · ↑↓ 选择 · Esc 关闭";

        // Custom keyword highlight rules (R5)
        highlights_title: "Custom Keyword Highlights", "自定义关键词高亮";
        highlights_desc: "Highlight custom words or regex patterns in plain terminal output using theme semantic colours. Skipped on alternate screens.", "按主题语义色在普通终端输出中实时高亮自定义关键词或正则；备用屏幕（如 vim/htop）自动跳过。";
        highlights_menu_entry: "Custom Highlight Rules…", "自定义关键词高亮…";
        highlights_scope_global: "Global rules", "全局规则";
        highlights_scope_session: "Current session", "当前会话";
        highlights_add: "Add rule", "新增规则";
        highlights_edit: "Edit", "编辑";
        highlights_delete: "Delete", "删除";
        highlights_save: "Save rule", "保存规则";
        highlights_cancel: "Cancel", "取消";
        highlights_name_label: "Rule name", "规则名称";
        highlights_name_placeholder: "e.g. OOM Killer", "例如：OOM 告警";
        highlights_pattern_label: "Pattern", "匹配内容";
        highlights_pattern_placeholder: "Keyword or regex pattern", "输入字面关键词或正则表达式";
        highlights_mode_literal: "Literal", "字面匹配";
        highlights_mode_regex: "Regex", "正则匹配";
        highlights_case_sensitive: "Case sensitive", "区分大小写";
        highlights_color_label: "Colour", "语义色";
        highlights_color_red: "Red", "红";
        highlights_color_yellow: "Yellow", "黄";
        highlights_color_green: "Green", "绿";
        highlights_color_blue: "Blue", "蓝";
        highlights_color_magenta: "Magenta", "品红";
        highlights_color_cyan: "Cyan", "青";
        highlights_empty_global: "No global custom highlight rules yet.", "尚未添加全局自定义高亮规则。";
        highlights_empty_session: "No session-only custom highlight rules for this terminal.", "当前会话尚未添加临时高亮规则。";
        highlights_no_session: "Open a terminal session to manage session-scoped highlight rules.", "请先打开终端会话后再管理会话级高亮规则。";
        highlights_import_json: "Import JSON", "导入 JSON";
        highlights_export_json: "Export JSON", "导出 JSON";
        highlights_import_apply: "Import rules", "确认导入";
        highlights_import_placeholder: "Paste exported highlight rules JSON here…", "在此粘贴导出的高亮规则 JSON…";
        highlights_exported_toast: "Highlight rules JSON copied to clipboard", "已复制高亮规则 JSON 到剪贴板";
        highlights_imported_toast: "Imported {count} custom highlight rules", "已导入 {count} 条自定义高亮规则";
        highlights_saved_toast: "Custom highlight rules updated", "已更新自定义高亮规则";

        // Port forwarding auto-start & live stats (R6)
        forward_auto_start_label: "Auto-start when host connects", "随主机连接自动启动";
        forward_auto_start_hint: "Starts automatically after SSH host key verification succeeds. Failures never disconnect the terminal.", "在 SSH 主机密钥校验通过后自动拉起；失败仅提示该规则，绝不中断主终端。";
        forward_auto_start_badge: "Auto-start", "随连接自启";
        forward_auto_start_exposed_notice: "Auto-start skipped for non-loopback bind; start manually to confirm exposure.", "非回环监听已跳过自动启动，请手动启动并确认暴露范围。";
        forward_stats_conns: "{count} active", "{count} 个活跃连接";
        forward_stats_traffic: "↑ {tx} · ↓ {rx}", "↑ {tx} · ↓ {rx}";

        // Snippets segmented line-by-line send & favorites quick bar (R6)
        snippet_send_mode_label: "Send mode", "发送模式";
        snippet_mode_all_at_once: "All at once", "一次性发送";
        snippet_mode_line_by_line: "Line by line", "按行分段发送";
        snippet_line_delay_label: "Delay between lines (ms)", "行间延迟（毫秒）";
        snippet_line_delay_placeholder: "0–10000", "0–10000";
        snippet_line_delay_invalid: "Enter a whole number between 0 and 10000 ms.", "请输入 0 到 10000 之间的整数毫秒值。";
        snippet_sending_progress: "Sending line {current}/{total}…", "正在分段发送第 {current}/{total} 行…";
        snippet_stop_sending: "Stop", "停止发送";
        snippet_quick_bar_toggle: "Favorite shortcut bar", "收藏快捷命令条";
        snippet_quick_bar_title: "Shortcuts", "快捷命令";
        snippet_quick_bar_empty: "No saved snippets yet. Create one from the Snippets library.", "暂无快捷命令，可在快捷命令库中添加。";
        snippet_quick_bar_close: "Hide bar", "收起";

        // Host multi-tags & safe ssh quick connect (R6)
        host_tags_label: "Tags", "标签";
        host_tags_placeholder: "Comma-separated tags, e.g. prod, web, cn", "逗号分隔标签，如 prod, web, cn";
        host_tags_hint: "Up to 16 tags, 32 characters each.", "最多 16 个标签，单个不超过 32 个字符。";
        host_filter_all_tags: "All tags", "全部标签";
        host_filter_tag_prefix: "Tag", "标签";
        quick_ssh_preview_hint: "Opens a temporary session without saving to your host library. You can save it with one click after connecting.", "将以临时会话打开，不会写入已保存主机库；连接后支持一键保存。";
        quick_ssh_field_host: "Host", "目标主机";
        quick_ssh_field_port: "Port", "端口";
        quick_ssh_field_user: "User", "用户名";
        quick_ssh_confirm: "Connect now", "确认连接";
        quick_ssh_rejected_title: "Direct SSH string rejected for safety", "出于安全原因已拦截该直连字符串";
    }
}

/// Returns the T8 terminal & operations strings for `locale`.
#[must_use]
pub const fn terminal_ops_ux_for(locale: Locale) -> &'static TerminalOpsUxStrings {
    match locale {
        Locale::English => &ENGLISH_TERMINAL_OPS_UX,
        Locale::Chinese => &CHINESE_TERMINAL_OPS_UX,
    }
}
