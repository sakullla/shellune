//! Wording of the workspace session actions and the session management page (R7).

use super::Locale;

locale_table! {
    /// Strings of the workspace session actions and the session management page.
    SessionsUxStrings, ENGLISH_SESSIONS_UX, CHINESE_SESSIONS_UX {
        /// Workspace menu entry that opens the session management page (R7).
        manage_sessions: "Manage sessions…", "会话管理…";
        /// Placeholder of the session management page search field (R7).
        sessions_search_placeholder:
            "Search sessions by name, host or address",
            "按名称、主机或地址搜索会话";
        /// Checkbox that shows only connected sessions (R7).
        connected_only: "Connected only", "仅显示已连接";
        /// Title shown when no session matches the search or filter (R7).
        no_match: "No sessions match", "没有符合条件的会话";
        /// Body shown with [`Self::no_match`].
        no_match_body:
            "Try another name or address, or clear the filter.",
            "请尝试其他名称或地址，或清除筛选。";
        /// Button that clears the session search and connected-only filter (R7).
        clear_filter: "Clear filter", "清除筛选";
        /// Workspace menu action that reconnects every ended session (R7).
        reconnect_all: "Reconnect all", "全部重新连接";
        /// Tooltip of the enabled reconnect-all action.
        reconnect_all_hint:
            "Reconnect every ended session in this window",
            "重新连接当前窗口中所有已结束的会话";
        /// Tooltip of the disabled reconnect-all action.
        reconnect_all_none:
            "No ended sessions to reconnect",
            "当前窗口没有可重新连接的会话";
        /// Workspace menu action that disconnects every open session (R7).
        disconnect_all: "Disconnect all", "全部断开连接";
        /// Tooltip of the enabled disconnect-all action.
        disconnect_all_hint:
            "Disconnect every open session in this window; closed records stay in the list",
            "断开当前窗口的所有已打开会话；已关闭的记录仍保留在列表中";
        /// Tooltip of the disabled disconnect-all action.
        disconnect_all_none:
            "No open sessions to disconnect",
            "当前窗口没有可断开的会话";
    }
}

/// The session management strings of one language.
#[must_use]
pub fn sessions_ux_for(locale: Locale) -> &'static SessionsUxStrings {
    match locale {
        Locale::English => &ENGLISH_SESSIONS_UX,
        Locale::Chinese => &CHINESE_SESSIONS_UX,
    }
}
