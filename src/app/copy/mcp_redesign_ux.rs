//! Wording of the redesigned MCP settings page and approval card (ADR-3, ADR-4).

use super::Locale;

locale_table! {
    /// Strings of the redesigned MCP settings and approval card.
    McpRedesignUxStrings, ENGLISH_MCP_REDESIGN_UX, CHINESE_MCP_REDESIGN_UX {
        /// Label of the client drop-down in the connect-a-client card.
        client_picker: "Client", "客户端";
        /// Title of the connect-a-client card.
        connect_title: "Connect a client", "接入客户端";
        /// One-line subtitle of the connect-a-client card.
        connect_hint: "Pick your client, then copy its configuration.", "选择客户端，然后复制它的配置。";
        /// Short label of the Streamable HTTP transport segment.
        transport_http: "HTTP", "HTTP 直连";
        /// Short label of the stdio bridge transport segment.
        transport_stdio: "stdio", "stdio 桥接";
        /// Short label of the token-as-environment-variable segment.
        token_env: "Env var", "环境变量";
        /// Short label of the inline-token segment.
        token_inline: "Inline", "内联";
        /// Title of the automatic-port callout.
        port_ephemeral_title: "Automatic port", "自动端口";
        /// Body of the automatic-port callout.
        port_ephemeral_body: "The port changes on every restart, so clients would need a new configuration.", "每次重启都会换端口，客户端需要重新配置。";
        /// Link beside the quick fix that opens Advanced at the port field.
        port_ephemeral_custom: "Custom…", "自定义…";
        /// Line beside the address after the listening port was made the fixed port.
        port_fixed_notice: "Fixed to port {port}; clients keep working", "已固定为端口 {port}，客户端无需改动";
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
        preview_hint_env: "Uses ${SHELLUNE_MCP_TOKEN}; export the token in your shell before launching the client.",
            "配置中使用 ${SHELLUNE_MCP_TOKEN}；启动客户端前请在终端导出令牌。";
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
        tools_count_badge: "{count} tools", "{count} 个工具";
        /// Overflow line in topbar popover when >4 client groups are connected.
        popover_more_clients: "+{count} more client(s)", "另有 {count} 个客户端";
        /// Retry button in topbar popover when server failed to start.
        popover_retry: "Retry", "重试";
        /// Button in audit log empty-filtered state to clear active filters.
        audit_reset_filters: "Reset filters", "重置筛选";
        /// Content header in approval card for SFTP upload.
        approval_sftp_upload_label: "Local source → remote destination (overwrites if target exists)",
            "本地源文件 → 远端目标（目标存在时将覆盖）";
        /// Content header in approval card for SFTP download.
        approval_sftp_download_label: "Local destination ← remote source (overwrites if local file exists)",
            "本地目标路径 ← 远端源文件（本地文件存在时将覆盖）";
        /// Content header in approval card for SFTP rename.
        approval_sftp_rename_label: "New remote path", "新的远端路径";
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
