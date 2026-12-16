//! Wording of the tab strip and the split pane heads: the bell and exit marks, the
//! pane count of a split tab and the pane head's controls.

use super::Locale;

locale_table! {
    /// Strings of the tab strip and the split pane heads.
    TabsPanesUxStrings, ENGLISH_TABS_PANES_UX, CHINESE_TABS_PANES_UX {
        /// What hovering a background tab's bell dot says.
        tab_mark_bell_tip:
            "A bell rang in this tab. Open the tab to clear the mark.",
            "此标签有响铃。打开标签即清除标记。";
        /// What hovering a background tab's command-end dot says.
        tab_mark_finished_tip:
            "A command ended in this tab. Open the tab to clear the mark.",
            "此标签中的命令已结束。打开标签即清除标记。";
        /// What hovering a split tab's pane count says: `{count}` is the number of panes
        /// and `{names}` their names, in tree order.
        tab_panes_tip: "{count} panes: {names}", "{count} 个窗格：{names}";
        /// What goes between two pane names in [`Self::tab_panes_tip`].
        tab_panes_separator: ", ", "、";
        /// How many panes a split tab holds, beside its name in the list of every tab:
        /// `{count}` is the number of panes.
        tab_list_panes: "{count} panes", "{count} 个窗格";
    }
}

/// The tab and pane head strings of one language.
#[must_use]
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
