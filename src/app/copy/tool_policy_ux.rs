//! Wording of the AI action permissions (R4): the settings page, the approval
//! shortcuts and the transcript status of a refused call.

use super::Locale;

locale_table! {
    /// Strings of the AI action permissions page, the "always allow" shortcuts and
    /// the transcript status of a call the policy refused.
    ToolPolicyStrings, ENGLISH_TOOL_POLICY, CHINESE_TOOL_POLICY {
        /// Settings item: the page's name.
        settings_item: "AI action permissions", "AI 操作权限";
        /// Under the page's name: what it governs.
        settings_hint:
            "What the built-in assistant and external MCP clients may do without asking. High-risk commands always ask.",
            "设置内置 AI 与外部 MCP 客户端无需询问即可执行的操作。高风险命令始终需要确认。";
        /// Capability: reading terminal output and command blocks.
        capability_read_terminal: "Read terminal content", "读取终端内容";
        /// Capability: running commands.
        capability_execute_command: "Run commands", "执行命令";
        /// Capability: typing text into a terminal.
        capability_type_text: "Type into the terminal", "向终端键入";
        /// Capability: creating or changing notes.
        capability_write_notes: "Write notes", "写笔记";
        /// Capability: SFTP writes, transfers, deletes and renames.
        capability_sftp_write: "SFTP writes", "SFTP 写入";
        /// Capability: connecting to a saved host.
        capability_connect_host: "Connect to hosts", "连接主机";
        /// Grant segment: refuse.
        grant_never: "Block", "禁止";
        /// Grant segment: ask each time.
        grant_ask: "Ask each time", "每次询问";
        /// Grant segment: run without asking.
        grant_always: "Allow", "允许";
        /// Shown when reading terminal content is set to ask.
        read_ask_note:
            "External MCP clients will be refused when they read; the built-in assistant asks for approval.",
            "外部 MCP 客户端的读取将被拒绝，内置 AI 会弹出审批。";
        /// Allow list: title.
        allow_title: "Allowed commands", "允许的命令";
        /// Allow list: what an entry does.
        allow_hint:
            "Simple commands that start with one of these run without asking. Quotes, variables, redirection, chaining or high risk still ask.",
            "以这些内容开头的简单命令无需询问即可运行；含引号、变量、重定向、串联或高风险时仍会询问。";
        /// Allow list: field placeholder.
        allow_placeholder: "e.g. git status", "例如 git status";
        /// Deny list: title.
        deny_title: "Blocked commands", "拒绝的命令";
        /// Deny list: what an entry does.
        deny_hint:
            "Commands that start with one of these are refused, in any part of a chained command.",
            "以这些内容开头的命令会被直接拒绝，串联命令中的任一段命中也会拒绝。";
        /// Deny list: field placeholder.
        deny_placeholder: "e.g. rm -rf", "例如 rm -rf";
        /// List: the add button.
        list_add: "Add", "添加";
        /// List: the remove button's tooltip.
        list_remove: "Remove", "移除";
        /// List: nothing added yet.
        list_empty: "None yet", "暂无";
        /// Page: puts every grant and list back to the defaults.
        reset_defaults: "Restore defaults", "恢复默认";
        /// User-facing approval actions and disclosures shared across AI and MCP.
        source_ai: "Built-in AI", "内置 AI";
        submitted: "Submitted · result pending", "已提交，结果待确认";
        policy_submitted: "Auto-submitted · result pending", "已自动提交，结果待确认";
        command_running: "Running · waiting for exit", "执行中，等待结果";
        command_timed_out: "Wait timed out · may still be running", "等待超时，命令可能仍在运行";
        terminal_draft_conflict: "Input changed or the prompt is unclear. Wait for a fresh prompt, or press Ctrl+C to discard the line before retrying.", "终端输入已变化或无法确认新提示符。请等待新提示符，或按 Ctrl+C 放弃当前输入后重试。";
        command_wait_cancelled: "Submitted · wait cancelled, command may still be running", "命令已提交，已停止等待，命令可能仍在运行";
        command_unknown: "Exit status unknown", "退出状态未知";
        command_succeeded: "Command succeeded", "执行成功";
        policy_command_succeeded: "Auto-approved · command succeeded", "自动放行，执行成功";
        approval_recursive: "Includes every file and subdirectory", "递归删除，包含所有文件和子目录";
        approval_nonrecursive: "Delete only this file or empty directory", "仅删除此文件或空目录，不递归";
        approval_new_title: "New title · {title}", "新标题 · {title}";
        approval_new_tags: "New tags · {tags}", "新标签 · {tags}";
        approval_clear_tags: "Remove all tags", "移除全部标签";
        approval_standard: "Standard risk · permission required", "普通风险 · 权限要求确认";
        approval_execute_once: "Run once", "仅执行这次";
        approval_read_once: "Read once", "允许本次读取";
        approval_allow_once: "Allow once", "仅允许这次";
        approval_review: "Review changes", "复核修改";
        approval_changed: "Risk increased. Review the final command and confirm again.", "风险已升高，请复核最终命令并再次确认。";
        approval_stale: "The target changed, closed or reconnected. Request a new review.", "目标已变更、关闭或重新连接，请重新发起请求。";
        approval_invalid: "Check the input before approving.", "请检查修改后的内容再批准。";
        approval_minimize: "Collapse review and return to work", "收起审批，返回当前操作";
        approval_restore: "Review this request", "展开待审批请求";
        approval_more: "Options", "更多选项";
        approval_reason: "Add reason for rejection", "填写拒绝理由";
        approval_grants: "Permissions", "授权选项";
        approval_chat: "Allow in this chat", "在本对话放行";
        approval_grant_chat: "Allow {tool} on all targets in this chat. Reset from the chat notice.", "本对话中所有目标均放行「{tool}」。可在对话提示中撤销。";
        approval_grant_all: "Allow “{capability}” for AI and all MCP clients until revoked in Permissions. High risk still asks.", "内置 AI 和所有 MCP 客户端将持续获准「{capability}」，可在操作权限中撤销。高风险仍须逐次确认。";
        approval_manage: "Manage permissions", "管理操作权限";
        /// Approval card and MCP banner: approve and stop asking for this capability.
        approval_always_allow: "Always allow this capability", "对该能力始终允许";
        /// Toast after "always allow": what changed and where to take it back.
        toast_always_allowed:
            "{capability} is now always allowed. Change it in Settings \u{203a} AI action permissions.",
            "已将“{capability}”设为总是允许，可在 设置 \u{203a} AI 操作权限 中撤销。";
        /// Approval card for a read: why a read asks.
        approval_read_note:
            "Reading terminal content is set to ask. Approving lets the assistant read this session's output.",
            "读取终端内容已设为询问。批准后助手将读取此会话的输出。";
        /// Transcript: a tool call the policy refused.
        tool_status_policy_denied: "Blocked by policy", "已被策略拒绝";
        /// Capability description: ReadTerminal.
        desc_read_terminal: "read_terminal_output, read_command_blocks, and session output resources",
            "read_terminal_output、read_command_blocks 与会话输出资源";
        /// Capability description: ExecuteCommand.
        desc_execute_command: "execute_terminal_command (subject to allow/deny lists and high-risk checks)",
            "execute_terminal_command（受允许/拒绝列表与高风险检查约束）";
        /// Capability description: TypeText.
        desc_type_text: "insert_terminal_text into an active shell prompt",
            "insert_terminal_text（向活动终端提示符键入文本）";
        /// Capability description: WriteNotes.
        desc_write_notes: "create_note, update_note, and append_note",
            "create_note、update_note 与 append_note";
        /// Capability description: SftpWrite.
        desc_sftp_write: "sftp_write_file, upload, download, delete, and rename",
            "sftp_write_file、上传、下载、删除与重命名";
        /// Capability description: ConnectHost.
        desc_connect_host: "connect_host to open a saved host via Shellune's local auth",
            "connect_host（通过本机鉴权打开已保存主机）";
        /// Cross-link card title on AI action permissions page.
        mcp_link_title: "Local MCP Server", "本地 MCP 服务";
        /// Cross-link status: running.
        mcp_status_running: "Running", "运行中";
        /// Cross-link status: stopped.
        mcp_status_stopped: "Stopped", "未运行";
        /// Cross-link button label.
        open_mcp_settings: "Open MCP settings", "打开 MCP 设置";
        /// Validation error when typing a non-plain allow-list rule.
        allow_invalid_entry: "Only plain ASCII words separated by spaces can auto-run (no quotes, pipes, $, globs or redirects).",
            "仅纯 ASCII 单词与空格组成的前缀可自动放行（不支持引号、管道、$、通配符或重定向）。";
        /// Notice when adding a duplicate allow/deny entry.
        list_duplicate_entry: "Already in this list.", "该条目已存在于列表中。";
        /// Warning when an allow-list rule is shadowed by Blocked commands.
        allow_shadowed_by_deny: "Note: \"{entry}\" is currently blocked by your Blocked commands list.",
            "提示：「{entry}」当前会被「拒绝的命令」拦截。";
        /// Warning when an allow-list rule is classified as high-risk.
        allow_high_risk_note: "Note: \"{entry}\" is flagged high-risk and will still ask for confirmation.",
            "提示：「{entry}」属于高风险命令，仍会弹出确认。";
        /// Label before quick-add preset chips.
        presets_label: "Quick add", "快速添加";
        /// Live dry-run command tester card title.
        tester_title: "Test a command", "测试命令策略";
        /// Live dry-run command tester hint.
        tester_hint: "Preview how current permissions, allow/deny lists, and high-risk checks treat a shell command.",
            "实时预览当前权限、允许/拒绝列表与高风险规则会如何处理一条命令。";
        /// Live dry-run command tester placeholder.
        tester_placeholder: "e.g. git status, sudo systemctl restart nginx, rm -rf /tmp/demo",
            "例如 git status、sudo systemctl restart nginx、rm -rf /tmp/demo";
        /// Tester verdict: runs automatically.
        tester_result_run: "Would allow without asking", "将自动放行（无需询问）";
        /// Tester verdict: asks standard confirmation.
        tester_result_ask: "Would ask for confirmation", "将弹出审批确认";
        /// Tester verdict: asks because high-risk.
        tester_result_ask_high_risk: "Would ask (High risk — always confirms)", "将弹出审批（高风险 — 始终确认）";
        /// Tester verdict: blocked by deny list.
        tester_result_deny_list: "Would block (matches \"{pattern}\")", "将被拒绝（命中「{pattern}」）";
        /// Tester verdict: blocked by capability grant Never.
        tester_result_deny_capability: "Would block (Run commands is set to Block)", "将被拒绝（「执行命令」已设为禁止）";
    }
}

/// The permission strings of one language.
#[must_use]
pub fn tool_policy_for(locale: Locale) -> &'static ToolPolicyStrings {
    match locale {
        Locale::English => &ENGLISH_TOOL_POLICY,
        Locale::Chinese => &CHINESE_TOOL_POLICY,
    }
}
