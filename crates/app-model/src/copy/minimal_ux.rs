//! Bilingual UI copy for the 4K scaling, minimalist redesign, group defaults,
//! one-click SSH public key deployment, SFTP inline editor, and command palette /
//! reconnect workflow polish (R1–R8).

use super::Locale;

locale_table! {
    /// Bilingual UI copy shared across the R1–R8 4K & minimalist redesign.
    MinimalUxStrings, ENGLISH_MINIMAL_UX, CHINESE_MINIMAL_UX {
        // R1: 4K / HiDPI 6-step zoom controls
        zoom_hint_4k: "Scales text, controls, and sidebars cleanly from 90% to 150%.", "在 90% 至 150% 间按比例缩放文字、控件与侧栏。";
        zoom_in: "Zoom in", "放大界面";
        zoom_out: "Zoom out", "缩小界面";
        zoom_reset: "Reset zoom (100%)", "重置缩放（100%）";

        // R2: Home & Vault minimalist list + optional spacious 2–3 column grid
        hosts_view_list: "List view", "列表视图";
        hosts_view_grid: "Spacious grid", "宽松网格";
        hosts_view_mode_section: "View", "视图";

        // R3: Merged 8 settings categories, workspace segments & collapsible Advanced
        settings_cat_appearance: "General & Appearance", "通用与外观";
        settings_cat_terminal: "Terminal", "终端";
        settings_cat_connection: "Connection & Monitor", "连接与监控";
        settings_cat_keys: "Shortcuts", "快捷键";
        settings_cat_workspace: "AI & MCP", "AI 与 MCP";
        settings_cat_security: "Security & Vault", "安全与密码库";
        settings_cat_data: "Data & Sync", "数据与同步";
        settings_cat_about: "About", "关于与更新";
        settings_advanced_heading: "Advanced settings", "高级设置";
        settings_advanced_show: "Show advanced", "展开高级设置";
        settings_advanced_hide: "Hide advanced", "收起高级设置";
        settings_terminal_group_rendering_buffer: "Rendering & scrollback", "渲染与缓冲区";
        settings_preview_show: "Show preview", "显示预览";
        settings_preview_hide: "Hide preview", "隐藏预览";
        settings_workspace_tab_ai: "AI assistant", "AI 助手";
        settings_workspace_tab_policy: "Permissions", "工具权限";
        settings_workspace_tab_local_mcp: "Local MCP", "本地 MCP";
        settings_workspace_tab_external_mcp: "External MCP", "外部 MCP";
        settings_open_vault: "Open Vault", "打开密码库";

        // R5: Group default configuration inheritance
        group_defaults_action: "Group settings…", "分组默认设置…";
        group_defaults_title: "Group defaults — {group}", "分组默认配置 — {group}";
        group_defaults_subtitle: "Hosts in this group inherit any fields set here unless overridden on the host.", "此分组及子分组下的主机将继承此处设置，除非主机单独覆盖。";
        group_defaults_clear: "Clear defaults", "清除分组默认";
        group_defaults_saved: "Saved group defaults for {group}", "已保存分组 {group} 的默认配置";
        group_defaults_cleared: "Cleared group defaults for {group}", "已清除分组 {group} 的默认配置";
        inherited_from_group: "Inherited from {group}", "继承自 {group}";
        inherited_from_global: "Inherited from global defaults", "继承自全局默认";
        inherited_keep_placeholder: "Inherit ({source})", "继承（{source}）";
        inherited_use_default: "Inherit", "继承上级";
        jump_chain_cycle_error: "Jump chain cycle detected: {chain}", "检测到跳板链环路：{chain}";
        vault_used_by_groups: "Referenced by {count} group default(s)", "被 {count} 个分组默认配置引用";

        // R6: One-click SSH public key deployment (ssh-copy-id)
        deploy_key_action: "Deploy public key…", "一键部署公钥…";
        deploy_key_title: "Deploy SSH public key", "部署 SSH 公钥到远端主机";
        deploy_key_subtitle: "Appends this public key safely to ~/.ssh/authorized_keys without duplicates.", "以幂等方式将此公钥写入远端 ~/.ssh/authorized_keys，不产生重复条目。";
        deploy_key_select_hosts: "Select SSH hosts", "选择目标 SSH 主机";
        deploy_key_no_ssh_hosts: "No saved SSH hosts available.", "暂无可部署的已保存 SSH 主机。";
        deploy_key_start: "Deploy ({count})", "开始部署（{count}）";
        deploy_key_cancel: "Cancel deployment", "取消部署";
        deploy_key_running: "Deploying…", "部署中…";
        deploy_key_status_pending: "Waiting", "等待中";
        deploy_key_status_deployed: "Deployed", "已部署";
        deploy_key_status_present: "Already present", "已存在";
        deploy_key_status_verified: "Verified", "已验证生效";
        deploy_key_status_verify_failed: "Verification failed", "验证失败";
        deploy_key_status_unverified: "Not verified", "未验证";
        deploy_key_status_failed: "Failed", "部署失败";
        deploy_key_status_cancelled: "Cancelled", "已取消";
        deploy_key_switch_auth: "Switch host auth to this key", "将成功主机切绑为此密钥";
        deploy_key_switch_auth_verified: "Switch verified hosts ({count}) to this key", "将已验证主机（{count}）切绑为此密钥";
        deploy_key_unverified_warning: "Verification failed on {count} host(s). Check remote sshd or permissions before switching auth.", "{count} 台主机写入后验证未通过，切换认证前请先检查远端 sshd 或权限配置。";
        deploy_key_switched_notice: "Switched {count} host(s) to this Vault key", "已将 {count} 台主机切绑为此密钥";
        deploy_key_err_auth: "Authentication failed", "认证失败";
        deploy_key_err_permission: "Permission denied on ~/.ssh", "远端 ~/.ssh 权限不足";
        deploy_key_err_readonly: "Remote filesystem is read-only", "远端文件系统只读";
        deploy_key_err_sftp: "SFTP is unavailable on this host", "目标主机不支持 SFTP";
        deploy_key_err_invalid: "Invalid SSH public key", "无效的 SSH 公钥";
        deploy_key_summary: "{deployed} deployed · {present} already present · {failed} failed", "{deployed} 台已部署 · {present} 台已存在 · {failed} 台失败";

        // R7: SFTP built-in light viewer & quick inline editor
        sftp_inline_edit: "Edit", "编辑";
        sftp_inline_preview: "Preview", "预览";
        sftp_inline_diff: "Review diff", "查看差异";
        sftp_inline_save: "Save to remote", "保存至远端";
        sftp_inline_saving: "Saving…", "正在保存…";
        sftp_inline_saved: "Saved {name}", "已保存 {name}";
        sftp_inline_discard: "Discard", "放弃修改";
        sftp_inline_unsaved_title: "Unsaved changes", "有未保存的修改";
        sftp_inline_unsaved_body: "Discard your edits to {name}?", "放弃对 {name} 的修改？";
        sftp_inline_find_placeholder: "Find in file…", "在文件中查找…";
        sftp_inline_replace_placeholder: "Replace with…", "替换为……";
        sftp_inline_replace: "Replace", "替换";
        sftp_inline_replace_all: "Replace all", "全部替换";
        sftp_inline_goto_placeholder: "Go to line…", "跳转到行……";
        sftp_inline_goto: "Go", "跳转";
        sftp_inline_find_case: "Match case", "区分大小写";
        sftp_inline_find_whole: "Whole word", "整词匹配";
        sftp_inline_find_regex: "Regular expression", "正则表达式";
        sftp_inline_find_next: "Next match", "下一个匹配";
        sftp_inline_find_prev: "Previous match", "上一个匹配";
        sftp_inline_undo: "Undo", "撤销";
        sftp_inline_redo: "Redo", "重做";
        sftp_inline_conflict_title: "Remote file changed", "远端文件已变更";
        sftp_inline_conflict_body: "This file changed on the server since it was loaded. Choose how to proceed.", "加载后远端文件已被外部修改，请选择处理方式。";
        sftp_inline_reload: "Reload remote", "重新加载";
        sftp_inline_force_save: "Overwrite remote", "强制覆盖";
        sftp_inline_too_large: "Too large for built-in editing (limit {limit}).", "超过内置编辑大小上限（{limit}）。";
        sftp_inline_binary: "Binary files cannot be edited inline.", "二进制文件不支持内置编辑。";
        sftp_inline_open_external: "Open in external editor", "用外部编辑器打开";
        sftp_inline_download: "Download", "下载文件";
        sftp_inline_diff_summary: "+{added} / -{removed} lines", "+{added} / -{removed} 行";
        sftp_inline_no_changes: "No changes", "无变更";

        // R8: Command palette, reconnect banner & SFTP follow/drop polish
        palette_group_layouts: "Layout templates", "布局模板";
        palette_group_settings: "Settings", "设置";
        palette_open_setting: "Open {name} settings", "打开{name}设置";
        palette_apply_layout: "Apply layout {name}", "应用布局 {name}";
        reconnect_waiting_limited: "Connection lost. Reconnecting in {seconds}s ({attempt}/{max})…", "连接已断开，{seconds} 秒后重连（第 {attempt}/{max} 次）…";
        reconnect_waiting_unlimited: "Connection lost. Reconnecting in {seconds}s (attempt {attempt})…", "连接已断开，{seconds} 秒后重连（第 {attempt} 次）…";
        reconnect_now: "Reconnect now", "立即重连";
        reconnect_stop: "Stop", "停止重连";
        reconnect_in_progress: "Reconnecting…", "正在重连…";
        sftp_follow_cwd: "Follow terminal folder", "跟随终端目录";
        sftp_drop_upload_hint: "Drop files to upload to {dir}", "松开以上传文件到 {dir}";
    }
}

/// Returns the R1–R8 minimalist & feature parity copy table for `locale`.
#[must_use]
pub fn minimal_ux_for(locale: Locale) -> &'static MinimalUxStrings {
    match locale {
        Locale::English => &ENGLISH_MINIMAL_UX,
        Locale::Chinese => &CHINESE_MINIMAL_UX,
    }
}

/// Returns the R1–R8 minimalist & feature parity copy table for the active window locale.
#[must_use]
pub fn minimal_ux() -> &'static MinimalUxStrings {
    minimal_ux_for(Locale::current())
}
