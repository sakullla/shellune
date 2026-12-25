//! Search below a remote directory, separate from filtering its listing.
use super::Locale;

locale_table! {
    SearchStrings, ENGLISH, CHINESE {
        bookmarks: "Directory bookmarks", "目录收藏";
        bookmarks_hint: "Directory bookmarks (Ctrl+B)", "目录收藏 (Ctrl+B)";
        local_scope: "Local directories on this device", "本机目录 · 仅保存在此设备";
        remote_scope: "Saved on this device for this SSH host", "仅保存在此设备 · 当前 SSH 主机";
        temporary: "Temporary connection · Bookmarks last until disconnect", "临时连接 · 收藏仅在本次连接有效";
        empty_bookmarks: "No bookmarks here. Add the current directory to come back to it later.", "这里还没有收藏。添加当前目录，方便下次打开。";
        add_directory: "Add current folder", "收藏当前目录";
        star_current: "Star current", "收藏当前";
        unstar_current: "Unstar current", "取消收藏";
        bookmark_name: "Bookmark name", "收藏名称";
        rename: "Rename", "重命名";
        remove: "Remove", "移除收藏";
        open: "Open", "打开";
        cancel: "Cancel", "取消";
        save: "Save", "保存";
        invalid: "Enter a valid bookmark name and directory.", "请检查收藏名称和目录。";
        duplicate: "This directory is already bookmarked.", "该目录已收藏。";
        changed: "Bookmarks changed. Reopen bookmarks and try again.", "收藏已更改，请重新打开收藏后再试。";
        storage_error: "Cannot access bookmarks on this device.", "无法读写此设备的目录收藏。";
        host_changed: "The saved SSH host has changed or disappeared. Check the connection.", "保存的主机已更改或删除，请核对连接。";
        unavailable: "Cannot open this folder. Check the connection and wait for any pending request.", "暂时无法打开该目录，请检查连接或等待当前请求完成。";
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
