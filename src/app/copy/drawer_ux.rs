//! Wording shared by the pages of the bottom drawer: the filter menu and the menu of a
//! row (R8).

use super::Locale;

locale_table! {
    /// Bilingual copy for the one-row toolbar and the row menus of the bottom drawer.
    DrawerUxStrings, ENGLISH_DRAWER_UX, CHINESE_DRAWER_UX {
        filter: "Filter", "筛选";
        filter_clear: "Clear this filter", "清除此筛选";
        filter_status: "Status", "状态";
        filter_host: "Host", "主机";
        filter_choose_host: "Choose host… ({count})", "选择主机…（{count}）";
        needs_decision: "{count} waiting for a decision", "{count} 项待处理";
        failed: "{count} failed", "{count} 项失败";
        more: "More actions", "更多操作";
        details_close: "Close details", "收起详情";
        copy_address: "Copy listening address", "复制监听地址";
    }
}

/// The drawer strings in one language.
#[must_use]
pub const fn drawer_ux_for(locale: Locale) -> &'static DrawerUxStrings {
    match locale {
        Locale::English => &ENGLISH_DRAWER_UX,
        Locale::Chinese => &CHINESE_DRAWER_UX,
    }
}
