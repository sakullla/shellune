//! Wording of the AI chat's refinements: the transcript, code block actions, failure
//! notices, the composer's hints, the empty page and the conversation list.

use super::Locale;

locale_table! {
    /// Strings of the AI chat's transcript, failures, composer and conversation list.
    AiUxStrings, ENGLISH_AI_UX, CHINESE_AI_UX {
    }
}

/// The AI chat strings of one language.
#[must_use]
// Nothing reads the table until the first entry lands; that task removes this.
#[allow(dead_code)]
pub fn ai_ux_for(locale: Locale) -> &'static AiUxStrings {
    match locale {
        Locale::English => &ENGLISH_AI_UX,
        Locale::Chinese => &CHINESE_AI_UX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ai_chat_tables_are_complete_and_translated() {
        super::super::assert_table_complete(
            &ai_ux_for(Locale::English).all(),
            &ai_ux_for(Locale::Chinese).all(),
        );
    }
}
