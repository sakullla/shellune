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

        // Command history (R2)
        history_title: "Command history", "命令历史";
        history_subtitle: "Local to this computer · never synced or backed up", "仅保存在本机 · 不随云同步或备份外传";
        history_search_placeholder: "Search commands or hosts…", "搜索命令或主机…";
        history_current_host: "Current host only", "仅当前主机";
        history_failed_only: "Failed only", "仅失败";
        history_source_manual: "Manual", "手动";
        history_source_ai: "AI", "AI";
        history_source_mcp: "MCP", "MCP";
        history_ok: "Succeeded", "成功";
        history_failed: "Failed, exit code {code}", "失败，退出码 {code}";
        history_count: "Ran {count} times", "执行 {count} 次";
        history_once: "Ran once", "执行 1 次";
        history_empty: "No commands recorded yet. Commands run in terminals, AI, or MCP appear here.", "暂无命令历史。在终端、AI 或 MCP 中执行过的命令会自动记录在此。";
        history_no_match: "No commands match the current filter.", "没有匹配当前筛选条件的命令。";
        history_delete: "Delete from history", "从历史中删除";
        history_clear_ask: "Clear history…", "清空历史…";
        history_insert: "Insert", "填入";
        history_run_confirm: "Run…", "执行…";
        history_quick_insert: "Insert in the current terminal without running", "填入当前终端，暂不执行";
        history_copy: "Copy command", "复制命令";
        history_reset: "Reset filters", "重置筛选";
        history_clear_confirm_count: "Clear all {count} commands on this device? This includes hidden results and cannot be undone.", "清空本机全部 {count} 条命令历史？包括筛选外的记录，清空后无法恢复。";
        history_read_only_clear: "Clear the {count} commands in memory? The unreadable file will be kept.", "清空内存中的 {count} 条命令？无法读取的本地文件会保留。";
        history_clear: "Clear history", "清空历史";
        history_clear_changed: "History changed. Review the updated list before clearing.", "历史记录有更新，请核对后再清空。";
        history_cleared_in_memory: "Cleared in-memory history. The file is unchanged.", "已清空内存中的历史记录，本机文件保持原样。";
        history_cleared: "Command history cleared", "已清空命令历史";
        history_save_failed: "The command history could not be saved. The change may be gone after a restart.", "命令历史保存失败，重启后此更改可能丢失。";
        history_local_shell: "Local shell", "本地终端";
        history_open_menu: "Command history…", "命令历史…";
        history_no_terminal: "No live terminal is on screen, so commands cannot be inserted or run. Searching still works.", "当前没有活动终端，无法填入或执行命令，仍可搜索。";
        history_read_problem: "Could not load command-history.json ({reason}). Existing file is preserved read-only and changes stay in memory only.", "无法读取 command-history.json（{reason}）。磁盘原文件将保持只读不覆盖，新记录和清空仅留在内存中。";
        history_retry_read: "Retry reading", "重新读取";
        history_retry_ok: "Command history reloaded.", "已重新读取命令历史。";
        history_retry_failed: "Still could not load command-history.json.", "仍无法读取 command-history.json。";

        // History & completion toggles + length bounds in Terminal Settings (R5)
        settings_command_history_title: "Command history", "命令历史";
        settings_command_history_desc: "Record completed commands locally and offer them in the command history. Existing history is kept when turned off.", "在本地记录已执行命令，并在命令历史中检索。关闭后停止记录并隐藏入口，已保存的历史不会被删除。";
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
        highlights_title: "Keyword highlights", "关键词高亮";
        highlights_desc: "Colours matching text in terminal output. Full-screen programs such as vim are left alone.", "为终端输出中的匹配内容着色，vim 等全屏程序不受影响。";
        highlights_menu_entry: "Keyword highlights…", "关键词高亮…";
        highlights_from_selection: "Highlight selection…", "高亮选中内容…";
        highlights_menu: "Import and export", "导入与导出";
        highlights_add: "New rule", "新增规则";
        highlights_edit: "Edit rule", "编辑规则";
        highlights_delete: "Delete", "删除";
        highlights_delete_prompt: "Delete the rule “{name}”? This cannot be undone.", "删除规则「{name}」？此操作无法撤销。";
        highlights_turn_on: "Turn on", "启用";
        highlights_turn_off: "Turn off", "停用";
        highlights_save: "Save", "保存";
        highlights_cancel: "Cancel", "取消";
        highlights_name_label: "Name (the match when empty)", "名称（留空时取匹配内容）";
        highlights_pattern_label: "Match", "匹配内容";
        highlights_pattern_placeholder: "Text to highlight", "要高亮的文字";
        highlights_advanced: "Advanced", "高级";
        highlights_advanced_hint: "Name, regular expression, case, session", "名称、正则、大小写、会话范围";
        highlights_regex: "Regular expression", "正则表达式";
        highlights_case_sensitive: "Case sensitive", "区分大小写";
        highlights_session_only: "This session only", "仅当前会话";
        highlights_color_label: "Colour", "颜色";
        highlights_color_red: "Red", "红";
        highlights_color_yellow: "Yellow", "黄";
        highlights_color_green: "Green", "绿";
        highlights_color_blue: "Blue", "蓝";
        highlights_color_magenta: "Magenta", "品红";
        highlights_color_cyan: "Cyan", "青";
        highlights_empty: "No rules yet. Add one here, or select text in a terminal and right-click it.", "还没有规则。可在此新增，或在终端中选中文字后右键添加。";
        highlights_no_session: "These rules are for one session only, and no terminal is open.", "这些规则仅用于单个会话，但当前没有打开的终端。";
        highlights_import_json: "Import JSON…", "导入 JSON…";
        highlights_export_json: "Copy as JSON", "复制为 JSON";
        highlights_import_title: "Import rules", "导入规则";
        highlights_import_apply: "Import", "导入";
        highlights_import_replace: "Replace rules", "替换规则";
        highlights_import_prompt: "Importing replaces the global rules and this session's rules ({old}) with the imported ones ({new}). Session rules in other tabs stay as they are. This cannot be undone.", "导入会用 {new} 条新规则替换全局规则与当前会话规则（共 {old} 条），其他标签的会话规则不受影响。此操作无法撤销。";
        highlights_import_placeholder: "Paste exported highlight rules JSON here…", "在此粘贴导出的高亮规则 JSON…";
        highlights_exported_toast: "Highlight rules copied as JSON", "已复制高亮规则 JSON";
        highlights_imported_toast: "Highlight rules imported: {count}", "已导入 {count} 条高亮规则";
        highlights_saved_toast: "Highlight rules updated", "已更新高亮规则";
        highlights_problem_name: "Enter a name without control characters.", "请输入不含控制字符的名称。";
        highlights_problem_name_long: "The name can have at most {max} characters.", "名称最多 {max} 个字符。";
        highlights_problem_empty: "Enter the text to highlight.", "请输入要高亮的内容。";
        highlights_problem_control: "The match must be one line without control characters.", "匹配内容只能是一行，且不含控制字符。";
        highlights_problem_long: "The match can have at most {max} characters.", "匹配内容最多 {max} 个字符。";
        highlights_problem_many: "There can be at most {max} global rules and {max} rules per session.", "全局规则与每个会话的规则各最多 {max} 条。";
        highlights_problem_duplicate: "Two rules have the same id.", "存在标识重复的规则。";
        highlights_problem_json: "This is not a valid highlight rules JSON.", "内容不是有效的高亮规则 JSON。";
        highlights_problem_version: "These rules were exported by a newer version of the app.", "这些规则由更新版本的应用导出，当前版本无法读取。";
        highlights_problem_field: "The JSON has a field that is not allowed: {field}.", "JSON 含有不允许的字段：{field}。";
        highlights_problem_complex: "The expression is too complex. Simplify it.", "表达式过于复杂，请简化。";
        highlights_regex_class: "Invalid expression: a “[” is not closed.", "正则无效：有「[」未闭合。";
        highlights_regex_group: "Invalid expression: the parentheses do not match.", "正则无效：括号不成对。";
        highlights_regex_repeat: "Invalid expression: a repetition such as * or {2} is used wrongly.", "正则无效：* 或 {2} 等重复符号使用有误。";
        highlights_regex_escape: "Invalid expression: an escape after “\\” is not known.", "正则无效：「\\」后的转义无法识别。";
        highlights_regex_unsupported: "Look-around and backreferences are not supported.", "不支持环视与反向引用。";
        highlights_regex_invalid: "Invalid regular expression.", "正则表达式无效。";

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

        // Command composer in the terminal pane (R2)
        composer_menu_entry: "Command input…", "命令输入框…";
        composer_title: "Command input", "命令输入框";
        composer_placeholder: "Type commands, one per line…", "输入命令，每行一条…";
        composer_delay_label: "Line interval (ms)", "行间间隔（毫秒）";
        composer_send: "Send lines", "逐行发送";
        composer_save_snippet: "Save as snippet", "保存为片段";
        composer_close: "Close command input", "关闭命令输入框";
        composer_history_hint: "↑/↓ host history · Esc restores the draft", "↑/↓ 主机历史 · Esc 恢复原草稿";
        composer_send_hint: "⌘/Ctrl+Enter sends", "⌘/Ctrl+Enter 发送";
        composer_empty: "Type a command first.", "请先输入命令。";

        // Host multi-tags & safe ssh quick connect (R6)
        host_tags_label: "Tags", "标签";
        host_tags_hint: "Up to 16 tags, 32 characters each.", "最多 16 个标签，单个不超过 32 个字符。";
        host_filter_all_tags: "All tags", "全部标签";
        host_filter_tag_prefix: "Tag", "标签";
        quick_ssh_preview_hint: "Temporary SSH session · Automatic authentication · Save after connecting", "临时 SSH 会话 · 自动认证 · 连接后可保存";
        quick_ssh_options: "Options", "连接选项";
        quick_ssh_options_hint: "Edit the address, port, user or authentication method (F2)", "修改地址、端口、用户名或认证方式（F2）";
        quick_ssh_confirm: "Connect now", "立即连接";
        quick_ssh_rejected_title: "Check the SSH address", "请检查 SSH 地址";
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
