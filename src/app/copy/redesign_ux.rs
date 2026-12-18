//! Wording of the shared redesign primitives (ADR-2): the read-only block's copy
//! button and the drop-down's empty list.

use super::Locale;

locale_table! {
    /// Strings of the shared redesign primitives.
    RedesignUxStrings, ENGLISH_REDESIGN_UX, CHINESE_REDESIGN_UX {
        /// Compact host list headings and actions.
        host_column: "Host", "主机";
        host_last_column: "Last used", "最近使用";
        host_switch: "Switch", "切回会话";
        host_sessions: "Choose a session", "选择要切回的会话";
        host_route_changed: "The saved connection changed. Check the destination and try again.", "连接信息已更改，请核对目标后重试。";
        host_session_gone: "This session has ended. Choose another session.", "该会话已结束，请重新选择。";
        host_session_new: "New connection", "另开连接";
        host_tab: "Tab", "标签";
        host_pane: "Pane", "窗格";
        /// Tooltip of a read-only block's copy button: it copies the whole text.
        readonly_copy: "Copy all", "复制全部";
        /// What a drop-down with no options says in place of its list.
        dropdown_empty: "No options", "暂无选项";
    }
}

/// The shared redesign strings of one language.
#[must_use]
pub fn redesign_ux_for(locale: Locale) -> &'static RedesignUxStrings {
    match locale {
        Locale::English => &ENGLISH_REDESIGN_UX,
        Locale::Chinese => &CHINESE_REDESIGN_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_primitive_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &redesign_ux_for(Locale::English).all(),
            &redesign_ux_for(Locale::Chinese).all(),
        );
    }
}
