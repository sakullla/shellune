//! Wording of the tab strip and the split pane heads: the bell and exit marks, the
//! pane count of a split tab and the pane head's controls.

use super::Locale;

locale_table! {
    /// Strings of the tab strip and the split pane heads.
    TabsPanesUxStrings, ENGLISH_TABS_PANES_UX, CHINESE_TABS_PANES_UX {
    }
}

/// The tab and pane head strings of one language.
#[must_use]
// Nothing reads the table until the first entry lands; that task removes this.
#[allow(dead_code)]
pub fn tabs_panes_ux_for(locale: Locale) -> &'static TabsPanesUxStrings {
    match locale {
        Locale::English => &ENGLISH_TABS_PANES_UX,
        Locale::Chinese => &CHINESE_TABS_PANES_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tab_and_pane_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &tabs_panes_ux_for(Locale::English).all(),
            &tabs_panes_ux_for(Locale::Chinese).all(),
        );
    }
}
