//! Wording of the AI x terminal linkage surfaces wired in the app: the shell
//! integration switches and empty states (R1), the failed-command hint (R2),
//! pre-send redaction (R5) and clickable file paths (R6).

use super::Locale;

locale_table! {
    /// Strings of the shell integration settings, the host switch, the block panel's
    /// empty states and clickable paths.
    TerminalLinkageStrings, ENGLISH_TERMINAL_LINKAGE, CHINESE_TERMINAL_LINKAGE {
        /// Terminal settings: the shell integration switch.
        settings_shell_integration: "Shell integration", "Shell 集成";
        /// Under the switch: what it does and what it never touches.
        settings_shell_integration_hint:
            "Loads command-block hooks into new local zsh, bash, fish and PowerShell sessions. Your own startup files are never changed.",
            "为新开的本地 zsh、bash、fish 与 PowerShell 会话加载命令块钩子，不会修改你自己的启动文件。";
        /// Terminal settings: the external editor command.
        settings_external_editor: "External editor", "外部编辑器";
        /// Under the editor field: how a clicked path is opened.
        settings_external_editor_hint:
            "Opens a file path clicked with \u{2318}/Ctrl in the terminal. Use {path}, {line} and {col}; leave it empty to use the system default.",
            "按住 \u{2318}/Ctrl 点击终端里的文件路径时用它打开。可使用 {path}、{line}、{col}；留空则使用系统默认应用。";
        /// The editor field's placeholder.
        settings_external_editor_placeholder:
            "e.g. code -g {path}:{line}:{col}",
            "例如 code -g {path}:{line}:{col}";
        /// Block panel, local shell: the integration is switched off.
        blocks_integration_off:
            "Shell integration is off, so no command blocks are recorded. Turn it on in Settings \u{203a} Terminal and open a new tab.",
            "Shell 集成已关闭，因此不会记录命令块。可在 设置 \u{203a} 终端 中开启，然后新开标签页。";
        /// Block panel, local shell: the shell is not one the integration covers.
        blocks_integration_unsupported:
            "Shell integration can't be loaded into this shell; zsh, bash, fish and PowerShell are supported. The grid is unchanged.",
            "无法为这个 Shell 加载集成，支持 zsh、bash、fish 与 PowerShell。网格保持原样。";
        /// Block panel, local shell: the integration scripts could not be written.
        blocks_integration_install_failed:
            "Shell integration couldn't be loaded: its scripts could not be written to Shellune's data folder. This shell started without command blocks; a new tab tries again.",
            "无法加载 Shell 集成：集成脚本无法写入 Shellune 的数据目录。此 Shell 已在无命令块的情况下启动，新开标签页会重试。";
        /// Block panel, SSH session: the host's remote integration is off.
        blocks_remote_integration_off:
            "Remote shell integration is off for this host. Turn it on in the host's advanced settings to record command blocks.",
            "此主机未开启远端 Shell 集成。可在主机的高级设置中开启，以记录命令块。";
        /// Block panel, SSH session: the bootstrap line was not typed.
        blocks_remote_integration_skipped:
            "Remote shell integration was not loaded: input arrived or a full-screen program started before the first shell prompt. Reconnect to try again.",
            "未加载远端 Shell 集成：在首个 Shell 提示符出现前已有输入或全屏程序启动。重新连接即可重试。";
        /// Host editor, advanced: the remote integration group's title.
        host_shell_integration_label: "Remote shell integration", "远端 Shell 集成";
        /// Host editor: the switch's off segment.
        host_shell_integration_off: "Off", "关闭";
        /// Host editor: the switch's on segment.
        host_shell_integration_on: "On", "开启";
        /// Host editor: what turning it on does on the server.
        host_shell_integration_note:
            "At the first prompt, types one self-erasing line that loads command-block hooks into bash or zsh. Nothing is written to the server.",
            "在首个提示符处键入一行会自行擦除的命令，为 bash 或 zsh 加载命令块钩子，不会在服务器上写入任何文件。";
        /// Toast: the editor command or the system opener failed.
        path_open_failed: "Couldn't open {path}", "无法打开 {path}";
        /// Toast: an SSH session without a file browser cannot show a clicked path.
        path_remote_unavailable:
            "This session has no file browser to show {path}",
            "此会话没有可用于显示 {path} 的文件浏览器";
        /// The failure hint over the terminal: which command failed and how.
        failure_hint_text: "Command failed (exit {code})", "命令失败（退出码 {code}）";
        /// The failure hint and block details: ask the assistant why it failed.
        failure_explain: "Explain", "解释";
        /// The failure hint and block details: ask the assistant for a fix.
        failure_fix: "Fix", "修复";
        /// The failure hint's close button.
        failure_dismiss: "Dismiss", "关闭";
        /// The question sent with a failed block for "Explain".
        failure_explain_prompt:
            "Explain why the attached command failed: the root cause and what the key lines of its output mean.",
            "请解释附带的命令为什么失败：说明根因，以及输出中关键行的含义。";
        /// The question sent with a failed block for "Fix".
        failure_fix_prompt:
            "The attached command failed. Give the safest fix as a corrected command, and say briefly what it changes.",
            "附带的命令执行失败了。请给出最安全的修复命令，并简要说明它改动了什么。";
        /// AI settings: the terminal linkage group's name.
        settings_linkage_item: "Terminal linkage", "终端联动";
        /// Under the group's name.
        settings_linkage_hint:
            "How the assistant works with your terminals.",
            "AI 助手与终端的协作方式。";
        /// AI settings: the failure hint switch.
        settings_failure_hint: "Failed command hint", "失败命令提示";
        /// Under the switch.
        settings_failure_hint_hint:
            "After a command fails, offers to explain or fix it with the assistant. Nothing is sent until you click.",
            "命令失败后提供“解释 / 修复”入口，点击前不会发送任何内容。";
        /// AI settings: the pre-send redaction switch.
        settings_redact: "Redact secrets before sending", "发送前遮蔽密钥";
        /// Under the switch.
        settings_redact_hint:
            "Replaces keys, tokens and passwords in attached terminal text before it reaches a model. The terminal and copies are unchanged.",
            "附带的终端文本在发给模型前替换其中的密钥、令牌与密码，终端显示与复制不受影响。";
        /// Chip preview: how many secrets were replaced.
        chip_redacted_count: "{count} redacted", "已遮蔽 {count} 处";
        /// Chip preview: the chip will be sent as it is.
        chip_unredacted_note: "{count} sent as is", "{count} 处将按原文发送";
        /// Chip preview: lift redaction for this chip.
        chip_send_original: "Send original", "显示原文发送";
        /// Chip preview: redact this chip again.
        chip_redact_again: "Redact again", "恢复遮蔽";
    }
}

/// The linkage strings of one language.
#[must_use]
pub fn terminal_linkage_for(locale: Locale) -> &'static TerminalLinkageStrings {
    match locale {
        Locale::English => &ENGLISH_TERMINAL_LINKAGE,
        Locale::Chinese => &CHINESE_TERMINAL_LINKAGE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_terminal_linkage_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &terminal_linkage_for(Locale::English).all(),
            &terminal_linkage_for(Locale::Chinese).all(),
        );
    }
}
