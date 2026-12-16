//! Wording of the redesigned MCP settings page and approval card (ADR-3, ADR-4).

use super::Locale;

locale_table! {
    /// Strings of the redesigned MCP settings and approval card.
    McpRedesignUxStrings, ENGLISH_MCP_REDESIGN_UX, CHINESE_MCP_REDESIGN_UX {
        /// Label of the client drop-down in the connect-a-client card.
        client_picker: "Client", "客户端";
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
