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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_terminal_pane_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &terminal_pane_ux_for(Locale::English).all(),
            &terminal_pane_ux_for(Locale::Chinese).all(),
        );
    }
}
