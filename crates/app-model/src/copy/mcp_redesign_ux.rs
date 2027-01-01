//! Wording of the redesigned MCP settings page and approval card (ADR-3, ADR-4).

use super::Locale;

locale_table! {
    /// Strings of the redesigned MCP settings and approval card.
    McpRedesignUxStrings, ENGLISH_MCP_REDESIGN_UX, CHINESE_MCP_REDESIGN_UX {
        external_empty: "Connect a server you trust to give Assistant access to its tools. You’ll be asked before each call by default.",
            "接入你信任的服务，让助手使用它的工具。默认每次调用都会先询问你。";
        external_unreadable: "Couldn’t read mcp_clients.json. Fix the file and reopen Shellune to edit servers.",
            "无法读取 mcp_clients.json。修复文件并重新打开 Shellune 后即可编辑服务。";
        external_edit: "Edit server", "编辑服务";
        external_enabled: "Connect on save", "保存后连接";
        external_disabled: "Disabled", "已停用";
        external_unlock: "Unlock Vault", "解锁保险库";
        external_connect: "Connect", "连接";
        external_permissions: "Permissions", "工具权限";
        external_default: "Default permission", "默认权限";
        external_inherit: "Default", "跟随默认";
        external_ask: "Ask", "询问";
        external_block: "Block", "禁止";
        external_allow: "Auto-allow", "自动允许";
        external_risk: "High-risk calls still require approval.", "高风险操作仍须单独批准。";
        external_unknown_tools: "Connect to set permissions for individual tools.", "连接后可为每个工具单独设置权限。";
        external_no_tools: "This server reported no tools.", "此服务未提供工具。";
        external_remove: "Remove “{name}”?", "移除「{name}」？";
        external_remove_detail: "This deletes its local configuration, permissions and saved credentials.",
            "将删除此服务在本机的配置、工具权限和已存凭据。";
        external_removed: "Removed “{name}”", "已移除「{name}」";
        external_save: "Save", "保存";
        external_save_done: "Saved “{name}”", "已保存「{name}」";
        external_save_busy: "Saving credentials to the Vault…", "正在将凭据保存到保险库…";
        external_name: "Server name", "服务名称";
        external_name_hint: "Team docs", "团队文档";
        external_timeout: "Timeout (s)", "超时（秒）";
        external_stdio: "Local · stdio", "本地进程 · stdio";
        external_http: "Streamable HTTP", "流式 HTTP";
        external_command: "Executable", "可执行程序";
        external_args: "Arguments", "启动参数";
        external_stdio_hint: "Runs directly without a shell. Quote arguments that contain spaces.",
            "直接执行程序，不经过 Shell。包含空格的参数请使用引号。";
        external_cwd: "Working directory", "工作目录";
        external_optional: "Optional", "可选";
        external_url: "Endpoint URL", "服务地址";
        external_plaintext: "Allow unencrypted HTTP to {host}. Other people on the network could read your credentials.",
            "允许向 {host} 发送明文 HTTP 请求。网络中的其他人可能读到凭据。";
        external_env: "Environment variables", "环境变量";
        external_headers: "HTTP headers", "HTTP 请求头";
        external_secret_hint: "Values are encrypted in the Vault.", "值将加密保存到保险库。";
        external_secret_replace: "Saving this transport replaces the other transport’s credentials.",
            "保存时会替换另一种连接方式的凭据。";
        external_add_secret: "Add row", "添加一行";
        external_remove_secret: "Remove this row", "移除此行";
        external_secret_value: "Secret value", "凭据值";
        external_secret_kept: "Leave blank to keep", "留空保留已存值";
        external_test_ok: "Test passed", "连接测试成功";
        external_test_busy: "Testing…", "正在测试…";
        external_test_failed: "Connection test failed", "连接测试失败";
        external_test_cancelled: "Connection test cancelled", "连接测试已取消";
        external_interrupted: "The connection was interrupted. Reconnect to try again.", "连接已中断，请尝试重连。";
        external_discard_question: "Discard unsaved changes?", "放弃未保存的更改？";
        external_discard: "Discard", "放弃更改";
        external_keep_editing: "Keep editing", "继续编辑";
        external_bad_name: "Enter a name of 1 to {max} characters.", "请输入 1 至 {max} 个字符的名称。";
        external_bad_timeout: "Enter 5–300 seconds or leave blank for 30.", "请输入 5 至 300 秒，留空使用默认的 30 秒。";
        external_bad_command: "Enter a valid executable name or path.", "请输入有效的程序名或路径。";
        external_bad_args: "Use up to {count} arguments with at most {max} characters each.",
            "最多可传入 {count} 个参数，每个参数不超过 {max} 个字符。";
        external_bad_cwd: "Enter a directory of up to {max} characters or leave this blank.",
            "工作目录可留空，路径不超过 {max} 个字符。";
        external_bad_url: "Enter a full HTTP or HTTPS URL without credentials.", "请输入完整的 HTTP 或 HTTPS 地址，请勿包含凭据。";
        external_no_consent: "Confirm plaintext HTTP or use HTTPS.", "请确认允许明文 HTTP，或改用 HTTPS。";
        external_bad_key: "Enter a valid, unique key name.", "请输入有效且不重复的名称。";
        external_bad_header: "Enter a unique HTTP header name without spaces or a colon.",
            "请输入有效且不重复的 HTTP 请求头名称，不含空格或冒号。";
        external_bad_value: "Remove line breaks or null characters from this value.",
            "请移除凭据值中的换行符或空字符。";
        external_key_limit: "Use at most {max} credentials per server.", "每个服务最多使用 {max} 项凭据。";
        external_credentials_missing: "Edit this server to replace missing Vault credentials.",
            "保险库中缺少凭据，请编辑此服务并重新输入。";
        external_missing_secret: "Enter a value or remove this row.", "请输入凭据值或移除此行。";
        external_changed_key: "Enter a new value after renaming a key.", "更改名称后请重新输入凭据值。";
        external_missing_stored: "This value was not found in the Vault. Enter it again.", "保险库中没有这个值，请重新输入。";
        external_vault_opening: "The Vault is opening. Try again in a moment.", "保险库正在打开，请稍后再试。";
        external_vault_locked: "Unlock the Vault before using saved credentials.", "请先解锁保险库再使用已存凭据。";
        local_stopped: "Off by default. When enabled, only local clients with a token can connect on 127.0.0.1. Tool calls follow your approval settings.",
            "默认关闭。开启后，仅允许本机客户端凭令牌连接 127.0.0.1。工具调用遵循你的审批设置。";
        local_running: "Turning this off disconnects clients and cancels pending requests.",
            "关闭后将断开客户端，并取消待审批请求。";
        local_waiting: "The server is enabled but has no active connection address.",
            "服务已启用，当前没有可用的监听地址。";
        local_change_port: "Change port", "更换端口";
        local_wait_copy: "Copy and test become available when the server starts listening.", "服务开始监听后即可复制配置和测试连接。";
        local_advanced: "Advanced", "高级设置";
        local_advanced_hint: "Port, approval timeout and token", "端口、审批超时与令牌";
        local_advanced_held: "Resolve the issue below to collapse this section.", "处理下方提示后即可收起。";
        local_port_hint: "Use 0 for automatic selection or 1–65535 for a fixed port.",
            "填 0 自动分配，或指定 1–65535 的固定端口。仅在本机保存。";
        local_timeout_hint: "Allow 15–600 seconds for approval before cancellation.",
            "未审批的请求超时后自动取消。可设置 15–600 秒，默认 120 秒。";
        local_token_hint: "Stored on this device only. Rotation invalidates the old token immediately.",
            "仅保存在本机系统凭据存储中。轮换后旧令牌立即失效。";
        local_env_hint: "Keep the token out of Git. Run the export command in your shell before starting the client.",
            "启动客户端前，请在终端执行导出命令，避免将令牌提交到 Git。";
        local_export_warning: "The export command includes the real token.", "导出命令包含真实令牌。";
        /// Label of the client drop-down in the connect-a-client card.
        client_picker: "Client", "客户端";
        /// Short label of the Streamable HTTP transport segment.
        transport_http: "HTTP", "HTTP 直连";
        /// Short label of the stdio bridge transport segment.
        transport_stdio: "stdio", "stdio 桥接";
        /// Short label of the token-as-environment-variable segment.
        token_env: "Env var", "环境变量";
        /// Short label of the inline-token segment.
        token_inline: "Inline", "内联";
        /// Body of the automatic-port callout.
        port_ephemeral_body: "Automatic ports may change on restart. Fix the port to keep this configuration.", "自动端口可能在重启后改变。固定端口可继续使用当前配置。";
        /// Link beside the quick fix that opens Advanced at the port field.
        port_ephemeral_custom: "Custom…", "自定义…";
        /// Line beside the address after the listening port was made the fixed port.
        port_fixed_notice: "Fixed to port {port}. Clients can keep their configuration.", "已固定为端口 {port}，客户端无需改动";
        /// Revokes every session of one connected-client group.
        clients_revoke_all: "Revoke all", "全部撤销";
        /// Tooltip of the toggle that shows the sessions of a group.
        clients_expand_tip: "Show each session", "显示各个会话";
        /// Tooltip of the toggle that hides the sessions of a group.
        clients_collapse_tip: "Hide the sessions", "收起会话";
        /// Toast after every session of one client was revoked.
        toast_clients_revoked: "Revoked {count} sessions of {client}", "已撤销 {client} 的 {count} 个会话";
        /// Who asks, in the approval card's title row.
        approval_from: "MCP · {caller}", "外部 MCP · {caller}";
        /// Tooltip of the "▾" beside Reject.
        deny_menu_tip: "More ways to reject", "更多拒绝方式";
        /// Reject's menu entry that shows the reason field.
        deny_with_reason: "Reject with a reason…", "拒绝并说明原因…";
        /// Tooltip of the approval card's edit icon.
        approval_edit_tip: "Edit before approving", "批准前编辑";
        /// Tooltip of the approval card's copy icon.
        approval_copy_tip: "Copy the whole content", "复制全部内容";
        /// Preview hint when Env var token mode is selected.
        preview_hint_env: "Export SHELLUNE_MCP_TOKEN in your shell before starting the client.",
            "启动客户端前，请在终端导出 SHELLUNE_MCP_TOKEN 环境变量。";
        /// Inline button in Env var mode that copies the shell export command.
        copy_export_cmd: "Copy export command", "复制导出命令";
        /// Tooltip for the copy export command button.
        copy_export_cmd_tip: "Copies the shell command that sets SHELLUNE_MCP_TOKEN",
            "复制设置 SHELLUNE_MCP_TOKEN 环境变量的终端命令";
        /// Toast after copying the export command.
        toast_export_copied: "Copied SHELLUNE_MCP_TOKEN export command",
            "已复制 SHELLUNE_MCP_TOKEN 导出命令";
        /// Link from MCP settings / popover to AI action permissions.
        manage_permissions: "Manage permissions", "管理操作权限";
        /// Live policy pill on a tool row: allowed without asking.
        tools_policy_allowed: "Allowed", "已允许";
        /// Live policy pill on a tool row: blocked by policy.
        tools_policy_blocked: "Blocked", "已禁止";
        /// Section heading for MCP Resources & Prompts inside Capabilities.
        tools_resources_prompts: "Resources & Prompts", "资源与提示词";
        /// Summary of exposed MCP resources.
        tools_resources_summary: "Resources: hosts, sessions, snippets, notes, session output, note body",
            "资源：主机、会话、片段、笔记、会话输出、笔记正文";
        /// Summary of exposed MCP resources when Notes are disabled.
        tools_resources_summary_no_notes: "Resources: hosts, sessions, snippets, session output",
            "资源：主机、会话、片段、会话输出";
        /// Summary of exposed MCP prompts.
        tools_prompts_summary: "Prompts: troubleshoot_session, diagnose_failed_command, runbook/*",
            "提示词：troubleshoot_session、diagnose_failed_command、runbook/*";
        /// Summary of exposed MCP prompts when Notes are disabled.
        tools_prompts_summary_no_notes: "Prompts: troubleshoot_session, diagnose_failed_command",
            "提示词：troubleshoot_session、diagnose_failed_command";
        /// Count pill beside the Capabilities / Exposed tools disclosure.
        /// Overflow line in topbar popover when >4 client groups are connected.
        popover_more_clients: "+{count} more client(s)", "另有 {count} 个客户端";
        /// Retry button in topbar popover when server failed to start.
        popover_retry: "Retry", "重试";
        /// Button in audit log empty-filtered state to clear active filters.
        audit_reset_filters: "Reset filters", "重置筛选";
        audit_short: "Up to 500 calls on this device", "仅保留本机最近 500 条记录";
        audit_count: "{shown} of {total} shown", "显示 {shown} / {total} 条记录";
        audit_confirm: "Clear all {count} records, including hidden ones? This cannot be undone.",
            "清空全部 {count} 条记录？筛选隐藏的记录也会清空，且无法恢复。";
        audit_confirm_one: "Clear this activity record? This cannot be undone.", "清空这条记录？清空后无法恢复。";
        audit_changed: "Activity changed. Review the current records before clearing them.",
            "记录已更新，请重新核对后再清空。";
        audit_clear_all: "Clear all", "全部清空";
        /// Content header in approval card for SFTP upload.
        approval_sftp_upload_label: "Local source → remote destination (overwrites if target exists)",
            "本地源文件 → 远端目标（目标存在时将覆盖）";
        /// Content header in approval card for SFTP download.
        approval_sftp_download_label: "Local destination ← remote source (overwrites if local file exists)",
            "本地目标路径 ← 远端源文件（本地文件存在时将覆盖）";
        /// Content header in approval card for SFTP rename.
        approval_sftp_rename_label: "New remote path", "新的远端路径";
        /// Host editor: heading of the per-host MCP/AI agent authorization switch (R6).
        host_mcp_access_label: "Allow MCP/AI agent use", "允许 MCP/AI agent 使用";
        /// Host editor: switch off segment for MCP authorization (R6).
        host_mcp_access_off: "Off", "关闭";
        /// Host editor: switch on segment for MCP authorization (R6).
        host_mcp_access_on: "On", "开启";
        /// Host editor: what enabling MCP authorization allows (R6).
        host_mcp_access_note:
            "Off by default. When on, MCP clients and the assistant may list this host and use its sessions, terminal and files. Tool policy and approvals still apply.",
            "默认关闭。开启后，MCP 客户端与助手可以列出此主机并使用其会话、终端和文件；工具权限与审批仍然生效。";
    }
}

/// The strings of one language.
#[must_use]
pub fn mcp_redesign_ux_for(locale: Locale) -> &'static McpRedesignUxStrings {
    match locale {
        Locale::English => &ENGLISH_MCP_REDESIGN_UX,
        Locale::Chinese => &CHINESE_MCP_REDESIGN_UX,
    }
}
