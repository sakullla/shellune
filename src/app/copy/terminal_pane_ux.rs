//! Wording of the terminal pane's own surfaces: the return-to-bottom pill, the command
//! blocks and their details, the tools menu and a pane whose session has ended.

use super::Locale;

locale_table! {
    /// Strings of the terminal pane's floating controls, command blocks and tools menu.
    TerminalPaneUxStrings, ENGLISH_TERMINAL_PANE_UX, CHINESE_TERMINAL_PANE_UX {
    }
}

/// The terminal pane strings of one language.
#[must_use]
// Nothing reads the table until the first entry lands; that task removes this.
#[allow(dead_code)]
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
