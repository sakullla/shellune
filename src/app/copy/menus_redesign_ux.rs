//! Wording of the layered session and terminal menus, the launcher and the disconnect notice (ADR-6, ADR-7, ADR-8).

use super::Locale;

locale_table! {
    /// Strings of the layered menus, the launcher and the disconnect notice.
    MenusRedesignUxStrings, ENGLISH_MENUS_REDESIGN_UX, CHINESE_MENUS_REDESIGN_UX {
        /// The submenu that holds a menu's less frequent commands.
        more_submenu: "More", "更多";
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
