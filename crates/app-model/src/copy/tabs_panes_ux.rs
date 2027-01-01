//! Wording of the tab strip and the split pane heads: the bell and exit marks, the
//! pane count of a split tab and the pane head's controls.

use super::Locale;

locale_table! {
    /// Strings of the tab strip and the split pane heads.
    TabsPanesUxStrings, ENGLISH_TABS_PANES_UX, CHINESE_TABS_PANES_UX {
        clear_filter: "Clear search", "清空搜索";
        no_tabs: "No open tabs", "暂无打开的标签";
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
        matched_pane: "Pane {slot} of {count}", "窗格 {slot} / {count}";
        tab_list_panes: "{count} panes", "{count} 个窗格";
        /// The tab context menu action that locks a tab (R7).
        tab_lock: "Lock tab", "锁定标签";
        /// The tab context menu action that unlocks a tab (R7).
        tab_unlock: "Unlock tab", "解锁标签";
        /// The tooltip of a locked tab's lock mark (R7).
        tab_locked_tip: "This tab is locked. Closing it asks first.", "此标签已锁定，关闭前会先确认。";
        /// The tab context menu action that reopens the most recently closed tab (R7).
        tab_reopen_closed: "Reopen closed tab", "重新打开已关闭的标签";
        /// Palette detail for reopening closed tabs (R7). `{count}` is how many are remembered.
        tab_reopen_closed_detail: "{count} closed tabs remembered", "已记住 {count} 个已关闭标签";
        /// Headline of the question asked before closing a locked tab (R7).
        tab_locked_close_title: "Close locked tabs?", "关闭已锁定的标签？";
        /// Lead of the list of sessions that a locked-tab close will disconnect (R7).
        tab_locked_close_lead: "{count} sessions will be disconnected:", "将断开 {count} 个会话：";
        /// The cancel choice of the locked-tab close question (R7).
        tab_locked_close_cancel: "Keep tabs open", "保持标签打开";
        /// The confirm choice of the locked-tab close question (R7).
        tab_locked_close_confirm: "Close tabs", "关闭标签";
        /// Settings item for tab and window startup behaviour (R7).
        tabs_windows_settings_label: "Tabs & windows", "标签与窗口";
        tabs_windows_settings_hint:
            "Double-click action, hover switching and restoring windows on startup",
            "双击动作、悬停切换与启动时恢复窗口";
        tab_double_click_label: "Double-click a tab", "双击标签时";
        tab_double_click_rename: "Rename", "重命名";
        tab_double_click_duplicate: "Duplicate", "复制";
        tab_double_click_close: "Close", "关闭";
        tab_hover_switch_label: "Hover to switch tabs", "悬停切换标签";
        tab_hover_off: "Off", "关闭";
        tab_restore_windows_label: "Restore windows on startup", "启动时恢复窗口";
        restore_window_keep: "Keep", "保留";
        restore_window_ask: "Ask", "每次询问";
        restore_window_discard: "Discard", "丢弃";
        /// Startup question shown when the preference is Ask (R7).
        restore_windows_question: "Restore previous windows?", "恢复上次的窗口？";
        restore_windows_question_body:
            "{count} saved windows with their tabs and splits can be restored. Start a blank window instead?",
            "可以恢复 {count} 个已保存窗口的标签与分屏。也可以改为打开空白窗口。";
        restore_windows_yes: "Restore windows", "恢复窗口";
        restore_windows_no: "Start blank", "打开空白窗口";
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
