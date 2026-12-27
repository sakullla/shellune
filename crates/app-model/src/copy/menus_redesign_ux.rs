//! Wording of the layered session and terminal menus, the launcher and the disconnect notice (ADR-6, ADR-7, ADR-8).

use super::Locale;

locale_table! {
    /// Strings of the layered menus, the launcher and the disconnect notice.
    MenusRedesignUxStrings, ENGLISH_MENUS_REDESIGN_UX, CHINESE_MENUS_REDESIGN_UX {
        /// Tooltip of the launcher's less frequent ways to open something.
        launcher_more: "More", "更多";
        pane_number: "Pane {index}", "窗格 {index}";
        copy_disabled: "Select terminal text to copy.", "选中终端里的文字后可复制。";
        paste_disabled: "No supported text or image is available to paste here.", "剪贴板里没有可在此粘贴的文本或图片。";
        clear_screen_hint: "Clears this pane’s screen, scrollback and command blocks.", "清空此窗格的屏幕内容、回滚记录和命令块。";
        clear_screen_disabled: "Return to the main terminal screen to clear it.", "返回终端主屏幕后可清空。";
        transfer_disabled: "Upload requires an active session with no transfer in progress.", "上传需要已连接的会话，且没有正在进行的终端传输。";
        /// The submenu of the right-click menu with the ways to split the pane.
        split_submenu: "Split", "拆分";
        /// The submenu of the session menu about saved commands.
        snippets_submenu: "Snippets", "代码片段";
        /// Choose a saved command for the current terminal.
        insert_snippet: "Insert…", "插入…";
        /// Open the library to create or edit a saved command.
        manage_snippets: "Manage…", "管理…";
        /// Show or hide the bar of favorite saved commands under the terminal.
        snippet_bar: "Shortcut bar", "快捷栏";
        /// The menu entry that adds a row to the selection, checked while it is in it.
        select_row: "Select", "选择";
        /// The submenu of the session menu about the session's log.
        logs_submenu: "Session log", "会话记录";
        /// Browse the saved logs of this session's target.
        view_logs: "View logs…", "查看记录…";
        /// The submenu of the session menu about files and ports.
        transfers_submenu: "Transfers and forwarding", "传输与转发";
        /// The port forwards of the session's own host.
        host_forwards: "This host's port forwards…", "本主机端口转发…";
        /// The submenu of the session menu about how the terminal draws its text.
        display_submenu: "Display", "显示";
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
