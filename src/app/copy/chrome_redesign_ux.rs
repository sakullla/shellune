//! Wording of the redesigned shell chrome and settings pages (ADR-9).

use super::Locale;

locale_table! {
    /// Strings of the redesigned chrome, settings pages and panels.
    ChromeRedesignUxStrings, ENGLISH_CHROME_REDESIGN_UX, CHINESE_CHROME_REDESIGN_UX {
        /// Tooltip of a ⋯ button that holds a surface's less frequent actions.
        more_actions: "More actions", "更多操作";
        /// Tooltip of the terminal's grid size, columns by rows, on the bar under it.
        terminal_grid_tip: "Terminal size (columns × rows)", "终端尺寸（列 × 行）";
    }
}

/// The strings of one language.
#[must_use]
pub fn chrome_redesign_ux_for(locale: Locale) -> &'static ChromeRedesignUxStrings {
    match locale {
        Locale::English => &ENGLISH_CHROME_REDESIGN_UX,
        Locale::Chinese => &CHINESE_CHROME_REDESIGN_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &chrome_redesign_ux_for(Locale::English).all(),
            &chrome_redesign_ux_for(Locale::Chinese).all(),
        );
    }
}
