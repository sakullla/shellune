//! Wording of the terminal pane's own surfaces: the return-to-bottom pill, the command
//! blocks and their details, the tools menu and a pane whose session has ended.

use super::Locale;

locale_table! {
    /// Strings of the terminal pane's floating controls, command blocks and tools menu.
    TerminalPaneUxStrings, ENGLISH_TERMINAL_PANE_UX, CHINESE_TERMINAL_PANE_UX {
        /// The return-to-bottom pill's words while new output waits below.
        jump_bottom_new: "New output \u{00b7} Jump to bottom", "有新输出 \u{00b7} 回到底部";
        /// The pill's short words, the step it falls back to in a narrow pane.
        jump_bottom: "Jump to bottom", "回到底部";
        /// How many lines below the view the live prompt is; never cut from the pill.
        /// The English form opens with a no-break space, the gap after the words.
        jump_bottom_lines: "\u{00a0}({lines})", "（{lines} 行）";
        /// The block details' button that holds the copies and the note.
        block_more: "More actions", "更多操作";
        block_collapse: "Close command details", "收起命令详情";
        block_hide: "Return to the classic terminal", "返回经典终端";
        block_ask: "Ask AI", "问 AI";
        block_explain_label: "Explain error", "分析原因";
        block_fix_label: "Suggest a fix", "修复建议";
        block_explain: "Ask AI to explain this failure", "向 AI 发送此命令，分析失败原因";
        block_fix: "Ask AI for a fix", "向 AI 发送此命令，获取修复建议";
        block_count: "{count} shown", "共 {count} 条";
        block_empty_output: "No output recorded", "没有记录到输出";
        block_waiting: "Waiting for output…", "等待输出…";
        block_command_missing: "No command recorded", "没有记录到命令";
        /// The filter drop-down's tooltip when the filters fold into one control.
        block_filter: "Show commands", "显示的命令";
    }
}

/// The terminal pane strings of one language.
#[must_use]
pub fn terminal_pane_ux_for(locale: Locale) -> &'static TerminalPaneUxStrings {
    match locale {
        Locale::English => &ENGLISH_TERMINAL_PANE_UX,
        Locale::Chinese => &CHINESE_TERMINAL_PANE_UX,
    }
}
