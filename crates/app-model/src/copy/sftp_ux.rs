//! Wording for SFTP external-edit auto-upload watching (R3), multi-format read-only
//! preview, send-path-to-terminal, column resizing, and drag-and-drop overlays (R4).

use super::Locale;

locale_table! {
    /// Bilingual copy for SFTP external edit watching, multi-format preview, and file panel UX.
    SftpUxStrings, ENGLISH_SFTP_UX, CHINESE_SFTP_UX {
        source_path: "Local file", "本机文件";
        local_destination: "Local folder", "本机目录";
        file_name: "File name", "文件名";
        octal_mode: "Octal permissions", "八进制权限";
        address: "Folder path", "目录路径";
        unavailable_title: "SFTP is unavailable", "无法使用 SFTP";
        unavailable_help: "This connection cannot list or edit remote folders.", "此连接无法浏览或管理远程目录。";
        permission_denied: "Permission denied for {path}", "没有权限访问 {path}";
        not_found: "Could not find {path}", "找不到 {path}";
        not_directory: "{path} is not a folder", "{path} 不是目录";
        already_exists: "{path} already exists", "{path} 已存在";
        lost: "The file connection was lost.", "文件连接已中断。";
        refused: "The server declined the file request.", "服务器拒绝了文件请求。";
        details: "Copy response", "复制服务器响应";
        retry: "Try again", "重试";
        scp_upload: "Upload via SCP", "通过 SCP 上传";
        scp_download: "Download via SCP", "通过 SCP 下载";
        only_hidden: "All items in this folder are hidden", "目录中只有隐藏项目";
        filtering: "Try a different name or clear the filter.", "换个名称试试，或清除筛选。";
        hidden_help: "Items with names starting with a dot are hidden.", "名称以点开头的文件和目录已隐藏。";
        local_source: "Local", "本机";
        dual_hint: "Browse local and remote folders side by side", "并排浏览本机与远程目录";
        single_hint: "Return to a single folder", "切回单栏浏览";
        view_job: "View in queue", "查看任务";
        resolve_conflict: "Review conflict", "处理同名文件";
        transfer_failures: "Failed ({count})", "失败 {count} 项";
        new_file: "New file", "新建文件";
        // External edit auto-upload watcher (R3)
        edit_title: "Editing externally: {path}", "外部编辑中：{path}";
        edit_watching: "Auto-upload on save", "保存自动回传";
        edit_paused: "Auto-upload paused", "已暂停自动回传";
        edit_manual_mode: "Manual upload", "仅手动回传";
        edit_uploading: "Uploading…", "回传中…";
        edit_reloading: "Reloading remote…", "拉取远端中…";
        edit_synced: "Synced", "已同步";
        edit_unsynced: "Unsaved changes", "待回传修改";
        edit_unchanged_skipped: "Saved without content change (not uploaded)", "文件无内容改动，已跳过上传";
        edit_pending_reconnect: "Session disconnected — local edits are preserved and will not silently overwrite remote after reconnect.", "会话已断开，本地修改已保留；重连后不会静默覆盖远端，请核对后手动回传。";
        edit_reconnected_confirm: "Session reconnected with pending local edits. Review and click Upload Now to sync, or reload remote.", "会话已重连，检测到断线期间的本地修改；请确认后手动点击「立即回传」，或重新拉取远端。";
        edit_conflict_banner: "Remote file changed since download ({expected} → {actual}). Choose how to proceed (local copy: {temp}):", "检测到远端文件已变化（{expected} → {actual}），请选择处理方式（本地副本：{temp}）：";
        edit_error_banner: "Upload failed (local copy preserved at {temp}): {reason}", "回传失败（已保留本地副本 {temp}）：{reason}";

        // External edit actions (R3)
        edit_upload_now: "Upload Now", "立即回传";
        edit_pause_auto: "Pause Auto", "暂停自动";
        edit_resume_auto: "Resume Auto", "恢复自动";
        edit_switch_manual: "Manual Only", "切手动";
        edit_switch_auto: "Auto Upload", "切自动";
        edit_stop_watching: "Stop Watching", "停止监听";
        edit_conflict_overwrite: "Overwrite Remote", "覆盖远端";
        edit_conflict_reload: "Reload Remote", "重新拉取远端";
        edit_conflict_keep_local: "Keep Local", "保留本地稍后处理";
        edit_reveal_temp: "Reveal Temp", "定位临时文件";
        edit_open_external: "Open Externally", "外部打开";

        // External edit toasts (R3)
        toast_auto_uploaded: "Auto-uploaded changes to remote", "已自动回传修改至远端";
        toast_manual_uploaded: "Uploaded changes to remote", "已回传修改至远端";
        toast_reloaded_remote: "Reloaded latest remote version", "已重新拉取远端最新版本";
        toast_keep_local: "Kept local edits; auto-upload paused", "已保留本地修改并暂停自动回传";
        toast_stopped_clean: "Stopped watching and cleaned up temp file", "已停止监听并清理临时文件";
        toast_stopped_dirty: "Stopped watching; local unsynced copy preserved", "已停止监听，未同步的本地临时副本已保留";
        toast_edit_failed: "External edit failed", "外部编辑失败";
        toast_edit_disconnected: "Session disconnected — external edits preserved locally until reconnect", "会话已断开，外部编辑的本地改动已保留；重连后请核对并手动回传";
        toast_edit_saved_offline: "Saved locally while disconnected; review and upload after reconnect", "断线期间的本地保存已保留，重连后请核对并手动回传";
        toast_edit_reconnected_confirm: "Reconnected with offline local edits — open Files to review and upload", "会话已重连且存在断线期间的本地修改，请打开文件面板核对后手动回传";
        toast_opening_external: "Downloading file to open externally…", "正在下载文件以使用外部程序打开…";
        toast_opened_external_readonly: "Opened externally (read-only temp copy)", "已使用外部程序打开（只读临时副本）";

        // Multi-format read-only preview (R4)
        preview_title: "Preview: {path}", "只读预览：{path}";
        preview_loading: "Loading preview in background…", "正在后台加载预览…";
        preview_decoding_image: "Decoding image in background…", "正在后台解码图片…";
        preview_cancel: "Cancel", "取消";
        preview_download: "Download", "下载";
        preview_open_external: "Open Externally", "外部打开";
        preview_close: "Close", "关闭";
        preview_zoom_fit: "Fit", "适应";
        preview_format_text: "Text", "文本";
        preview_format_markdown: "Markdown", "Markdown 文档";
        preview_format_json: "JSON", "JSON 格式";
        preview_format_csv: "CSV", "CSV 表格";
        preview_format_image: "Image", "图片";
        preview_oversized: "File ({size}) exceeds the {limit} read-only preview limit. Download or open it externally instead.", "文件体积（{size}）超过 {limit} 只读预览上限，请改为下载或外部打开。";
        preview_binary: "Binary or unsupported file format cannot be previewed inline. Download or open it externally.", "检测到二进制或暂不支持内联预览的文件格式，请改为下载或外部打开。";
        preview_corrupt_image: "Image could not be decoded ({reason}). Download or open it externally.", "图片解码失败（{reason}），请改为下载或外部打开。";
        preview_failed: "Preview could not be loaded ({reason}). Download or open it externally.", "预览加载失败（{reason}），请改为下载或外部打开。";
        preview_truncated_notice: "Preview truncated to stay responsive.", "内容较长，已截断展示以保持流畅。";
        preview_csv_truncated: "Showing first {shown} rows.", "仅展示前 {shown} 行。";

        // Send path to terminal, column resize, drag-drop (R4)
        menu_send_path_terminal: "Send Path to Terminal", "发送路径至终端";
        toast_path_sent: "Sent path to terminal input", "已发送路径至终端输入行";
        toast_path_no_dir: "No remote directory is currently open", "当前无可用的远端目录";
        toast_path_control_chars: "Path contains control characters; refused to send to terminal", "路径包含控制字符，已拒绝发送到终端";
        toast_path_no_terminal: "No active terminal pane for this session", "未找到当前会话的活跃终端";
        toast_path_disconnected: "Terminal is disconnected; cannot send path", "终端已断开连接，无法发送路径";
        toast_path_alt_screen: "Terminal is running a full-screen program; skipped sending path", "终端正处于全屏交互程序（如 vim/top），已跳过发送路径";
        drop_overlay_title: "Drop to upload into {dir}", "松开鼠标以上传至 {dir}";
        drop_overlay_hint: "Files upload via SFTP; folders upload recursively.", "文件通过 SFTP 上传，文件夹将递归上传。";
        drop_unresolvable_source: "Could not resolve dropped items as readable local files or folders. Drag from your system file manager or use Upload.", "无法解析拖入的来源（不是可读的本地文件或文件夹），请从系统文件管理器拖入或使用「上传」按钮。";
        col_resize_tip: "Drag to resize column; double-click to reset", "拖拽调整列宽，双击恢复默认";
        dock_to_bottom: "Dock SFTP in bottom drawer", "将 SFTP 停靠至底部抽屉";
        dock_to_right: "Dock SFTP in right panel", "将 SFTP 停靠至右侧面板";
        show_local: "Show local files", "显示本机文件";
        show_remote: "Show remote files", "显示远程文件";
        filter_toggle: "Filter by name (Ctrl+F)", "按名称筛选 (Ctrl+F)";
        sort_name: "Sort by name", "按名称排序";
        sort_permissions: "Sort by permissions", "按权限排序";
        sort_owner: "Sort by owner", "按所有者排序";
        sort_group: "Sort by group", "按所属组排序";
        sort_size: "Sort by size", "按大小排序";
        sort_modified: "Sort by modified time", "按修改时间排序";
        sort_hint: "Press to sort; press again to reverse", "点击按此列排序；再次点击反向";
        column_owner: "Owner", "所有者";
        column_group: "Group", "所属组";
        show_permissions_column: "Show permissions column", "显示权限列";
        hide_permissions_column: "Hide permissions column", "隐藏权限列";
        show_owner_column: "Show owner column", "显示所有者列";
        hide_owner_column: "Hide owner column", "隐藏所有者列";
        show_group_column: "Show group column", "显示所属组列";
        hide_group_column: "Hide group column", "隐藏所属组列";
        rwx_owner: "Owner", "所有者";
        rwx_group: "Group", "所属组";
        rwx_other: "Other", "其他";
        recursive_apply: "Apply to everything inside this folder", "递归应用到文件夹内全部内容";
        local_permissions_unavailable: "POSIX permissions are not supported on local files on this platform.", "当前平台不支持读取或修改本地文件的 POSIX 权限。";
        more_actions: "More file actions", "更多文件操作";
        dock_layout: "Switch dock layout", "切换停靠栏布局";
        close_panel: "Close files", "关闭文件面板";
        local_preview_reveal: "Reveal in Folder", "在文件夹中显示";
        local_opened_external: "Opened local file in external editor", "已在外部编辑器中打开本地文件";
        local_file_missing: "Local file could not be read", "无法读取本地文件";
        // Directory navigation, remembered folders and conflict details (R4)
        back: "Back", "后退";
        forward: "Forward", "前进";
        recent: "Recent folders", "最近目录";
        directory_fallback: "Could not open {path}; showing the default folder instead.", "无法打开 {path}，已改为显示默认目录。";
        conflict_local_line: "Local: {size} · modified {modified}", "本地：{size} · 修改时间 {modified}";
        conflict_remote_line: "Remote: {size} · modified {modified}", "远端：{size} · 修改时间 {modified}";
        conflict_unknown: "Unknown", "未知";
    }
}

/// The SFTP UX strings in one language.
#[must_use]
pub const fn sftp_ux_for(locale: Locale) -> &'static SftpUxStrings {
    match locale {
        Locale::English => &ENGLISH_SFTP_UX,
        Locale::Chinese => &CHINESE_SFTP_UX,
    }
}
