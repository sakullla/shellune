//! Search below a remote directory, separate from filtering its listing.
use super::Locale;

locale_table! {
    SearchStrings, ENGLISH, CHINESE {
        title: "Find in subfolders", "查找子目录";
        name: "File or folder name", "文件或目录名称";
        home: "Home folder", "主目录";
        prompt: "Enter part of a name to search this folder and its subfolders.", "输入名称的一部分，查找当前目录及其子目录。";
        start: "Search", "开始查找";
        stop: "Stop", "停止";
        close: "Back to files", "返回文件";
        running: "Searching…", "正在查找…";
        complete: "Search complete", "查找完成";
        stopped: "Search stopped", "查找已停止";
        empty: "No matching names", "没有匹配的名称";
        disconnected: "Search interrupted. Connection lost.", "连接已断开，查找中断。";
        limited: "Search limit reached. Narrow the search.", "查找已达上限，请缩小范围。";
        skipped: "Unread folders: {count}", "未能读取 {count} 个目录";
        locate: "Show in folder", "在所在目录中显示";
        gone: "This result moved or changed. Nothing was selected.", "查找结果已移动或发生变化，未选中任何项。";
    }
}

pub fn for_locale(locale: Locale) -> &'static SearchStrings {
    match locale {
        Locale::English => &ENGLISH,
        Locale::Chinese => &CHINESE,
    }
}

#[cfg(test)]
#[test]
fn search_actions_and_outcomes_are_localized() {
    for (english, chinese) in ENGLISH.all().iter().zip(CHINESE.all()) {
        assert!(!english.is_empty() && !chinese.is_empty());
        assert_ne!(*english, chinese);
    }
}
