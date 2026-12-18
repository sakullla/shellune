//! Wording of the redesigned MCP settings page and approval card (ADR-3, ADR-4).

use super::Locale;

locale_table! {
    /// Strings of the redesigned MCP settings and approval card.
    McpRedesignUxStrings, ENGLISH_MCP_REDESIGN_UX, CHINESE_MCP_REDESIGN_UX {
        /// Label of the client drop-down in the connect-a-client card.
        client_picker: "Client", "客户端";
        /// Title of the connect-a-client card.
        connect_title: "Connect a client", "接入客户端";
        /// One-line subtitle of the connect-a-client card.
        connect_hint: "Pick your client, then copy its configuration.", "选择客户端，然后复制它的配置。";
        /// Short label of the Streamable HTTP transport segment.
        transport_http: "HTTP", "HTTP 直连";
        /// Short label of the stdio bridge transport segment.
        transport_stdio: "stdio", "stdio 桥接";
        /// Short label of the token-as-environment-variable segment.
        token_env: "Env var", "环境变量";
        /// Short label of the inline-token segment.
        token_inline: "Inline", "内联";
        /// Title of the automatic-port callout.
        port_ephemeral_title: "Automatic port", "自动端口";
        /// Body of the automatic-port callout.
        port_ephemeral_body: "The port changes on every restart, so clients would need a new configuration.", "每次重启都会换端口，客户端需要重新配置。";
        /// Link beside the quick fix that opens Advanced at the port field.
        port_ephemeral_custom: "Custom…", "自定义…";
        /// Line beside the address after the listening port was made the fixed port.
        port_fixed_notice: "Fixed to port {port}; clients keep working", "已固定为端口 {port}，客户端无需改动";
        /// Revokes every session of one connected-client group.
        clients_revoke_all: "Revoke all", "全部撤销";
        /// Tooltip of the toggle that shows the sessions of a group.
        clients_expand_tip: "Show each session", "显示各个会话";
        /// Tooltip of the toggle that hides the sessions of a group.
        clients_collapse_tip: "Hide the sessions", "收起会话";
        /// Toast after every session of one client was revoked.
        toast_clients_revoked: "Revoked {count} sessions of {client}", "已撤销 {client} 的 {count} 个会话";
        /// Who asks, in the approval card's title row.
        approval_from: "MCP · {caller}", "外部 MCP · {caller}";
        /// Tooltip of the "▾" beside Reject.
        deny_menu_tip: "More ways to reject", "更多拒绝方式";
        /// Reject's menu entry that shows the reason field.
        deny_with_reason: "Reject with a reason…", "拒绝并说明原因…";
        /// Tooltip of the approval card's edit icon.
        approval_edit_tip: "Edit before approving", "批准前编辑";
        /// Tooltip of the approval card's copy icon.
        approval_copy_tip: "Copy the whole content", "复制全部内容";
    }
}

/// The strings of one language.
#[must_use]
pub fn mcp_redesign_ux_for(locale: Locale) -> &'static McpRedesignUxStrings {
    match locale {
        Locale::English => &ENGLISH_MCP_REDESIGN_UX,
        Locale::Chinese => &CHINESE_MCP_REDESIGN_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &mcp_redesign_ux_for(Locale::English).all(),
            &mcp_redesign_ux_for(Locale::Chinese).all(),
        );
    }
}
