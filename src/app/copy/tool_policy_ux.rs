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
        grant_never: "Never", "从不";
        /// Grant segment: ask each time.
        grant_ask: "Ask", "询问";
        /// Grant segment: run without asking.
        grant_always: "Always", "总是";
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
