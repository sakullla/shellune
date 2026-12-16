//! Wording of the layered session and terminal menus, the launcher and the disconnect notice (ADR-6, ADR-7, ADR-8).

use super::Locale;

locale_table! {
    /// Strings of the layered menus, the launcher and the disconnect notice.
    MenusRedesignUxStrings, ENGLISH_MENUS_REDESIGN_UX, CHINESE_MENUS_REDESIGN_UX {
        /// The submenu that holds a menu's less frequent commands.
        more_submenu: "More", "更多";
        /// The submenu of the session menu that splits and connects something else there.
        split_with_submenu: "Split and connect", "拆分并连接";
        /// Its entry that opens the launcher for a split on the right.
        split_with_right: "On the right…", "右侧…";
        /// Its entry that opens the launcher for a split below.
        split_with_down: "Below…", "下方…";
        /// The submenu of the session menu with the tab's own commands.
        tab_submenu: "Tab", "标签";
        /// The submenu of the session menu with the window's tools.
        tools_submenu: "Tools", "工具";
        /// The submenu of the session menu that closes other tabs.
        close_more_submenu: "Close more", "关闭更多";
        /// The label of the font-size row of the session menu.
        font_row: "Font size", "字号";
        /// Tooltip of the font-size value: what a press does and the terminal size.
        font_value_tip: "{reset} · terminal {grid}", "{reset} · 终端 {grid}";
        /// Tooltip of the smaller step.
        font_smaller_tip: "Smaller", "缩小";
        /// Tooltip of the larger step.
        font_larger_tip: "Larger", "放大";
        /// Tooltip of a launcher row's icon that opens it in a split on the right.
        launcher_open_right: "Open in a split on the right", "在右侧分屏打开";
        /// Tooltip of a launcher row's icon that opens it in a split below.
        launcher_open_down: "Open in a split below", "在下方分屏打开";
        /// The launcher's hint for the modifier keys: `{right}` and `{down}` name them.
        launcher_modifier_hint: "{right} split right · {down} split below", "{right} 右侧分屏 · {down} 下方分屏";
        /// The chip of a launcher opened for a split on the right.
        launcher_chip_right: "→ Split right", "→ 右侧分屏";
        /// The chip of a launcher opened for a split below.
        launcher_chip_down: "↓ Split below", "↓ 下方分屏";
        /// Tooltip of the chip's clear button.
        launcher_chip_clear: "Open in a new tab instead", "改为在新标签打开";
        /// The compact launcher action that opens quick connect.
        launcher_quick: "Quick connect", "快速连接";
        /// The compact launcher action that creates a host.
        launcher_new_host: "New host", "新建主机";
        /// The compact launcher action that imports hosts.
        launcher_import: "Import", "导入";
        /// The disconnect notice: the session state and the short reason.
        banner_sentence: "{headline}: {reason}", "{headline}：{reason}";
        /// Short reason: the credentials were refused at one hop of a jump chain.
        reason_auth_hop: "authentication failed at hop {hop}", "第 {hop} 跳认证失败";
        /// Short reason: the credentials were refused.
        reason_auth: "authentication failed", "认证失败";
        /// Short reason: the connection timed out.
        reason_timeout: "connection timed out", "连接超时";
        /// Short reason: the connection was refused.
        reason_refused: "connection refused", "连接被拒绝";
        /// Short reason: the host could not be reached or resolved.
        reason_unreachable: "host unreachable", "主机不可达";
        /// Short reason: the remote side closed the connection.
        reason_remote_closed: "closed by the remote side", "远端关闭了连接";
        /// Short reason: the server identity changed or was not accepted.
        reason_identity: "server identity not trusted", "服务器身份未受信任";
        /// Short reason: the program exited with a code.
        reason_exit_code: "exited with code {code}", "退出码 {code}";
    }
}

/// The strings of one language.
#[must_use]
pub fn menus_redesign_ux_for(locale: Locale) -> &'static MenusRedesignUxStrings {
    match locale {
        Locale::English => &ENGLISH_MENUS_REDESIGN_UX,
        Locale::Chinese => &CHINESE_MENUS_REDESIGN_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &menus_redesign_ux_for(Locale::English).all(),
            &menus_redesign_ux_for(Locale::Chinese).all(),
        );
    }
}
