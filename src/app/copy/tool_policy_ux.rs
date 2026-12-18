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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tool_policy_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &tool_policy_for(Locale::English).all(),
            &tool_policy_for(Locale::Chinese).all(),
        );
    }
}
