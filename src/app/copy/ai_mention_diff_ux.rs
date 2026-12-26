//! Wording for AI `@` multi-context mention menu and SFTP write line-level diff
//! approval previews (R7, R9).

use super::Locale;

locale_table! {
    /// Localized strings for AI `@` mention popover and SFTP write diff previews.
    AiMentionDiffStrings, ENGLISH_AI_MENTION_DIFF, CHINESE_AI_MENTION_DIFF {
        /// Compact footer/header hint in the `@` mention popover.
        mention_menu_hint: "@ Context · ↑↓ select · ↵ attach · Esc close",
            "@ 引用上下文 · ↑↓ 选择 · ↵ 附加 · Esc 关闭";
        slash_menu_hint: "/ Commands · ↑↓ select · ↵ use · Esc close", "/ 快捷指令 · ↑↓ 选择 · ↵ 使用 · Esc 关闭";
        scope_overview: "Overview", "概览";
        scope_services: "Services", "服务";
        scope_ports: "Ports", "端口";
        /// Group heading for open terminal sessions' recent output.
        mention_group_sessions: "Terminal sessions", "终端会话";
        /// Group heading for current terminal command blocks.
        mention_group_blocks: "Current commands", "当前命令块";
        /// Group heading for Runbook notes.
        mention_group_notes: "Runbook notes", "运维笔记";
        /// Group heading for desensitized saved host metadata.
        mention_group_hosts: "Host info (desensitized)", "脱敏主机信息";
        /// Badge indicating the currently active terminal session.
        mention_badge_current: "Current", "当前";
        /// Detail text for a terminal session's recent output entry.
        mention_session_output_detail: "Recent output", "最近输出";
        /// Detail text for a desensitized host metadata entry.
        mention_host_desensitized: "Desensitized host info", "脱敏主机信息";
        /// Heading for the SFTP write change preview card.
        diff_heading: "Change preview", "变更预览";
        /// Heading shown while editing SFTP write content live.
        diff_live_heading: "Live diff preview", "实时 Diff 预览";
        /// Badge for a newly created remote file.
        diff_new_file_badge: "New file", "新建文件";
        /// Summary for creating a new remote file.
        diff_new_file_summary: "Remote file does not exist yet and will be created ({lines} lines · {size}).",
            "远端文件尚不存在，批准后将新建此文件（{lines} 行 · {size}）。";
        /// Badge when proposed content has no line differences against the current remote file.
        diff_unchanged_badge: "No line changes", "无行级变更";
        /// Summary when proposed content matches the current remote file.
        diff_unchanged_summary: "Proposed content matches the current remote file ({lines} lines).",
            "待写入内容与当前远端文件一致（共 {lines} 行）。";
        /// Badge when the file exceeds the line-level diff limit.
        diff_truncated_badge: "Diff truncated", "差异已截断";
        /// Summary when detailed diff hunks were omitted due to line limit.
        diff_truncated_summary: "File exceeds the line-diff limit ({old_lines} → {new_lines} lines, +{added} -{removed}). Detailed hunks are omitted; review carefully before approving.",
            "文件超过行级比对上限（{old_lines} → {new_lines} 行，+{added} -{removed}），已省略逐行明细，请审慎核对后再批准。";
        /// Warning badge when line-level diff could not be computed for an existing/unknown remote file.
        diff_overwrite_risk_badge: "Overwrite risk", "覆盖风险";
        /// Warning when the current remote file is binary or exceeds 256 KiB (size unknown).
        diff_binary_or_large: "Cannot compute line diff: the current remote file is binary or exceeds the 256 KiB preview limit. Approving will overwrite the existing remote file.",
            "无法生成行级 Diff：当前远端文件为二进制或超过 256 KiB 比对上限。批准后将直接覆盖现有远端文件。";
        /// Warning when the current remote file is binary or exceeds 256 KiB (with reported size).
        diff_binary_or_large_sized: "Cannot compute line diff: the current remote file is binary or exceeds the 256 KiB preview limit ({size}). Approving will overwrite the existing remote file.",
            "无法生成行级 Diff：当前远端文件为二进制或超过 256 KiB 比对上限（{size}）。批准后将直接覆盖现有远端文件。";
        /// Warning when reading the current remote file failed prior to approval.
        diff_read_failed: "Cannot compute line diff: failed to read the current remote file ({reason}). Approving may overwrite existing remote content.",
            "无法生成行级 Diff：读取当前远端文件失败（{reason}）。批准后可能覆盖现有远端内容。";
        /// Notice shown when a collapsed diff preview hides additional lines.
        diff_more_lines: "… {count} more diff lines (expand to view more)",
            "…… 其余 {count} 行差异已折叠（展开查看更多）";
        /// Notice shown when an expanded diff preview caps extreme line counts.
        diff_cap_reached: "… {count} additional diff lines omitted for responsiveness",
            "…… 其余 {count} 行差异已省略以保持界面流畅";
    }
}

/// Returns localized `@` mention and SFTP diff preview strings for `locale`.
#[must_use]
pub fn ai_mention_diff_for(locale: Locale) -> &'static AiMentionDiffStrings {
    match locale {
        Locale::English => &ENGLISH_AI_MENTION_DIFF,
        Locale::Chinese => &CHINESE_AI_MENTION_DIFF,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_and_diff_tables_are_localized_and_non_empty() {
        let en = ai_mention_diff_for(Locale::English);
        let zh = ai_mention_diff_for(Locale::Chinese);
        assert_eq!(en.all().len(), zh.all().len());
        for (en_str, zh_str) in en.all().into_iter().zip(zh.all()) {
            assert!(!en_str.trim().is_empty());
            assert!(!zh_str.trim().is_empty());
            assert_ne!(
                en_str, zh_str,
                "expected localized translation for {en_str:?}"
            );
        }
    }
}
