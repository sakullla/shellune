//! Wording of the AI chat's refinements: the transcript, code block actions, failure
//! notices, the composer's hints, the empty page and the conversation list.

use super::Locale;

locale_table! {
    /// Strings of the AI chat's transcript, failures, composer and conversation list.
    AiUxStrings, ENGLISH_AI_UX, CHINESE_AI_UX {
        /// Tooltip of a question's header: when it was sent, as a full local date and time.
        msg_sent_at: "Sent {when}", "发送于 {when}";
        /// Tooltip of a reply's header: when it arrived, as a full local date and time.
        msg_replied_at: "Replied {when}", "回复于 {when}";
        /// Group heading of a question's keyboard menu.
        user_menu_group: "Your message", "你的消息";
        /// Why a question cannot be edited while its conversation is still replying.
        user_menu_edit_busy: "Wait for the reply to finish", "等待回复完成后再编辑";
        /// A code block's Copy button, in words.
        code_copy_label: "Copy", "复制";
        /// A code block's Insert button, in words.
        code_insert_label: "Insert", "插入终端";
        /// A code block's Run button, in words.
        code_run_label: "Run", "运行";
        /// Tooltip of a code block's More button, holding the saves.
        code_more: "More code actions", "更多代码操作";
        /// Insert's tooltip naming the terminal the code goes to.
        code_insert_target: "Insert into {name} (not run)", "插入到 {name}（不执行）";
        /// Run's tooltip naming the terminal it runs in.
        code_run_target: "Run in {name} (asks before sending)", "在 {name} 中运行（发送前确认）";
        /// Run's tooltip for a destructive command, naming the terminal.
        code_run_risky_target: "Caution: destructive command. Runs in {name} only after you review and confirm it",
            "注意：危险命令。仅在你核对并确认后于 {name} 中执行";
        /// Failure reason: the provider refused the key or its permissions.
        failure_auth: "The provider rejected the API key or its permissions. Check the key in the provider settings.",
            "服务商鉴权失败，请在服务商设置中检查 API Key 或权限。";
        /// Failure reason: rate limited, no wait given.
        failure_rate_limited: "The provider is limiting requests. Wait a moment, then retry.",
            "触发服务商限流，请稍后重试。";
        /// Failure reason: rate limited with the wait the provider asked for.
        failure_rate_limited_after: "The provider is limiting requests. Retry in {secs} s.",
            "触发服务商限流，建议 {secs} 秒后重试。";
        /// Failure reason: the request took too long.
        failure_timeout: "The request timed out. Retry, or pick a faster model.", "请求超时。可重试或换用更快的模型。";
        /// Failure reason: the provider could not be reached.
        failure_network: "Could not reach the provider. Check the network or proxy.", "无法连接服务商，请检查网络或代理。";
        /// Failure reason: the service is down for now, with its status code.
        failure_unavailable: "The service is unavailable right now (HTTP {status}).", "服务暂时不可用（HTTP {status}）。";
        /// Failure reason: another error status from the provider.
        failure_provider: "The provider returned an error (HTTP {status}).", "服务商返回错误（HTTP {status}）。";
        /// Failure reason: the provider reported an error inside its reply stream.
        failure_provider_stream: "The provider reported an error while replying.", "服务商在回复过程中报告了错误。";
        /// Failure reason: the reply could not be read.
        failure_invalid_response: "The provider's reply could not be read.", "服务商返回的内容无法解析。";
        /// Failure reason: the provider's settings are not usable.
        failure_config: "The provider settings are not valid. Check them in the provider settings.",
            "服务商配置无效，请在服务商设置中检查。";
        /// Failure reason: anything else.
        failure_other: "The reply failed.", "回复失败。";
        /// Shows the raw, redacted error under a failure.
        failure_details_show: "Details", "详情";
        /// Hides the raw error again.
        failure_details_hide: "Hide details", "收起详情";
        /// Opens the model drop-down after a failure.
        failure_change_model: "Change model", "换模型";
        /// Opens the provider of the failed turn in Settings.
        failure_provider_settings: "Provider settings", "服务商设置";
        /// Tooltip and name of the find bar's close button.
        find_bar_close: "Close find", "关闭查找";
        /// Tooltip of the find bar's previous-match button.
        find_bar_prev: "Previous match (Shift+Enter)", "上一个匹配（Shift+Enter）";
        /// Tooltip of the find bar's next-match button.
        find_bar_next: "Next match (Enter)", "下一个匹配（Enter）";
        /// Live status while the model is streaming arguments for a tool call.
        tool_preparing: "Preparing {tool} ({size})…", "正在生成 {tool}（{size}）…";
        /// Tool round trips are separate from the number of individual calls.
        tool_step_badge: "Tool rounds {step}/{max}", "工具轮次 {step}/{max}";
        tool_calls: "{count} tool calls", "{count} 次工具调用";
        tool_steps: "{count} tool steps", "{count} 个工具步骤";
        tool_one_step: "1 tool step", "1 个工具步骤";
        command_may_run: "The command may still be running. Check the terminal before retrying.", "命令可能仍在运行，重试前请先检查终端。";
        tool_read_metrics: "Read resource usage", "读取资源用量";
        tool_read_processes: "Inspect processes", "查看进程";
        tool_read_runtime: "Inspect services and containers", "查看服务与容器";
        tool_ended: "No result", "未收到结果";
        tool_unknown: "Unknown status", "状态未知";
        tool_submitted: "Submitted", "已提交";
        tool_wait_timeout: "Wait timed out", "等待超时";
        tool_wait_stopped: "Stopped waiting", "已停止等待";
        tool_status_total: "{count} × {state}", "{count} 次{state}";
        tool_details: "View tool activity", "查看调用记录";
        tool_hide_details: "Collapse tool activity", "收起调用记录";
        /// Chat controls affect this conversation. Server permissions remain in Settings.
        mcp_manage: "Manage servers", "管理服务";
        mcp_chat_scope: "Use in this chat", "在本对话中使用";
        mcp_pure_chat: "Pure Chat uses no tools. Switch to Assistant to use the selected servers.", "纯聊天不会调用工具。切换到排障助手后才会使用选中的服务。";
        mcp_disabled: "Disabled in Settings", "已在设置中停用";
        mcp_tools_ready: "{active} of {total} tools allowed", "已允许 {active} / {total} 个工具";
        mcp_one_ready: "1 tool allowed", "已允许 1 个工具";
        mcp_no_tools: "No tools available", "暂无可用工具";
        mcp_none_enabled: "No tools enabled for this chat", "当前对话没有可用的外部工具";
        mcp_issues: "Needs attention · {count}", "{count} 个服务需处理";
        /// The current prompt and recent history consume part of the model window.
        usage_title: "Context and usage", "上下文与用量";
        usage_window: "Estimated context", "预计上下文占用";
        usage_window_live: "Current request", "当前请求占用";
        usage_tokens: "{used} of {limit} tokens", "{used} / {limit} tokens";
        usage_session: "Conversation usage", "对话累计用量";
        usage_partial: "Only replies with reported usage are included.", "仅统计服务商返回用量的回复。";
        usage_compact_effect: "The first {count} messages will be sent to the model and replaced by a summary.", "将把最早的 {count} 条消息发送给模型，生成摘要并替换这些消息。";
        usage_details: "View context and usage", "查看上下文与用量";
        drafting: "Draft kept here. Send it once the reply finishes.", "草稿已保留，回复结束后可发送。";
        drafting_compact: "Send after reply", "回复结束后可发送";
        /// The most recent provider report can predate the last visible answer.
        usage_latest_hint: "Latest report, all rounds: {in_latest} in / {out_latest} out · Reported total: {detail}",
            "最近有记录的回复各轮合计：输入 {in_latest} / 输出 {out_latest} · 已报告总量：{detail}";
        /// Subtle divider shown in long threads where older messages are outside the sent context window.
        history_cutoff_hint: "Earlier messages above stay local · Last {limit} messages are sent as context",
            "以上更早消息仅保留在本地 · 发送时附带最近 {limit} 条作为上下文";
        loading_file: "Reading {name}", "正在读取 {name}";
        wait_files: "Wait for files to load or remove them before sending.", "请等待文件读取完成，或移除后发送。";
        attachment_failed: "Could not attach file", "无法添加附件";
        attachment_updated: "Updated attachment with the latest file", "已用最新文件更新附件";
        attachment_stale: "The conversation or connection changed. The file was not attached.", "对话或连接已变化，文件未加入消息。";
        attachment_missing: "This file is unavailable. Refresh the folder and try again.", "该文件已不可用，请刷新目录后重试。";
        attach_search: "Search notes, commands and files", "搜索笔记、命令和文件";
        attach_local: "Choose local files…", "选取本地文件…";
        attach_local_tip: "Text files up to 256 KiB each", "单个文本文件不超过 256 KiB";
        attach_local_query: "file local computer upload", "文件 本地 电脑 上传";
        attach_selection_empty: "Select text first", "请先选择终端文本";
        attach_catalog_stale: "This list is out of date. Reopen it and choose again.", "列表已变化，请重新打开后选择。";
        /// Tooltip and name of the button that removes one attached context chip.
        chip_remove: "Remove {name}", "移除 {name}";
        /// Tooltip and name of the button that closes a chip's preview.
        chip_preview_close: "Close preview", "关闭预览";
        chip_body: "Content", "正文";
        chip_prompt: "Sent text", "发送格式";
        chip_show_prompt: "Check the exact text sent for this attachment", "核对这个附件实际发送的完整文本";
        chip_summary: "{count} attached · Select to review", "已附加 {count} 项 · 点击预览";
        chip_originals: "{count} with redaction off", "{count} 项未开启脱敏";
        chip_unavailable: "Preview unavailable", "无法预览";
        chip_empty: "Empty content", "内容为空";
        chip_clipped: "Truncated", "已截断";
        chip_local: "Local", "本地";
        chip_exit: "Exit {code}", "退出码 {code}";
        chip_selection: "Selection", "终端选区";
        chip_recent: "{source} · {lines} lines", "{source} · {lines} 行";
        chip_output: "Recent output", "最近输出";
        chip_host: "Host", "主机";
        chip_monitor: "Monitor", "监控";
        chip_file: "File", "文件";
        chip_command: "Command", "命令";
        chip_snippet: "Snippet", "快捷命令";
        chip_note: "Note", "笔记";
        /// Tooltip and name of the button copying a tool call's input.
        tool_copy_input: "Copy input", "复制输入";
        /// Tooltip and name of the button copying a tool call's result.
        tool_copy_result: "Copy result", "复制结果";
        /// Retries what a storage banner is about: reading or saving the file again.
        storage_retry: "Retry", "重试";
        history_unsaved: "Chat history has unsaved changes. Retry before closing Shellune.", "对话记录尚未保存，关闭 Shellune 前请重试。";
        history_cleared_one: "Messages cleared from this chat", "已清空当前对话的消息";
        /// Opens the AI provider settings from a banner.
        open_settings: "Open settings", "打开设置";
        /// The model trigger's tooltip on a narrow composer: the model, then the token count.
        model_with_usage: "{model} · {usage}", "{model}（{usage}）";
        /// Tooltip of the token count when the provider reported usage.
        usage_reported_hint: "Reported by the provider: {detail}", "服务商报告的用量：{detail}";
        /// Tooltip of the token count when it is estimated.
        usage_estimated_hint: "Estimated from the text, about 4 characters per token: {detail}. The provider reported no usage.",
            "按字符估算（约 4 个字符 / token）：{detail}。服务商未报告用量。";
        /// Tooltip of the mode switch: the mode in force and what each mode does.
        mode_hint: "Mode: {mode}. Assistant can use terminal and file tools; sensitive actions ask for your approval. Pure Chat only talks and calls no tools. Click to switch.",
            "当前模式：{mode}。排障助手可调用终端、文件等工具，敏感操作需你审批；纯聊天只对话，不调用任何工具。点击切换。";
        /// The one line of an empty conversation (R6).
        empty_hint: "Ask anything. Terminal text is sent only when you attach it.", "直接提问即可，终端内容只在你附加后才会发送。";
        /// Empty page suggestion: attach the active terminal's recent output and ask.
        empty_recent_output: "Ask about the recent terminal output", "附上最近终端输出提问";
        /// Its tooltip: what is attached.
        empty_recent_output_detail: "Attaches the last 100 lines of {name}", "附上 {name} 最近 100 行输出";
        /// The question the recent-output suggestion puts in the composer.
        recent_output_prompt: "What does this terminal output show? Is anything wrong?",
            "这段终端输出说明了什么？有没有问题？";
        /// Tooltip of a contextual suggestion: it attaches, it does not send.
        empty_attach_hint: "Attaches it to your message. Nothing is sent until you press Send.",
            "附加到输入框，按发送前不会发出任何内容。";
        /// Conversation list heading: updated today.
        history_today: "Today", "今天";
        /// Conversation list heading: updated yesterday.
        history_yesterday: "Yesterday", "昨天";
        /// Conversation list heading: updated in the five days before yesterday.
        history_week: "Previous 7 days", "过去 7 天";
        /// Conversation list heading: anything older.
        history_earlier: "Earlier", "更早";
        /// The line under the empty conversation list.
        sidebar_empty_hint: "Conversations appear here after you send a message.", "发送消息后，对话会显示在这里。";
        history_clear: "Clear search", "清空搜索";
        history_reset: "Show all conversations", "查看全部对话";
        history_in_scope: "No conversations in this group", "此范围内暂无对话";
        history_count: "{count} results", "{count} 个结果";
        history_one: "1 result", "1 个结果";
        history_keys: "↑ ↓ Select · Enter Open", "↑ ↓ 选择 · 回车打开";
        history_body_match: "Message {index}", "第 {index} 条消息";
        history_sending: "Replying…", "正在回复…";
        history_ask: "Needs approval", "等待审批";
        history_one_message: "1 message", "1 条消息";
        history_legacy: "Saved chat", "已保存对话";
        history_replace: "Regenerating will replace this reply and remove the next {count} messages.", "重新生成会替换这条回复，并删除之后的 {count} 条消息。";
        history_replace_one: "Regenerating will replace this reply and remove the next message.", "重新生成会替换这条回复，并删除之后的 1 条消息。";
        history_regenerate: "Replace reply", "替换回复";
        history_regenerate_hint: "Regenerate from here…", "从这里重新生成…";
        history_stop_clear: "Stop and clear", "停止并清空";
        history_stop_clear_prompt: "Stop this reply and clear all messages in this chat? This cannot be undone.", "停止当前回复并清空这段对话中的所有消息？此操作无法撤销。";
        /// Tooltip of the All filter.
        scope_all_hint: "All: every saved conversation", "全部：所有已保存的对话";
        /// Tooltip of the Global filter.
        scope_global_hint: "Global: conversations started away from any terminal, such as on this page",
            "全局：不在任何终端旁开始的对话，例如在本页面开始的";
        /// Tooltip of the Hosts filter.
        scope_hosts_hint: "Hosts: conversations started beside a saved host's session; they stay with that host",
            "主机：在已保存主机的会话旁开始的对话，归属于该主机";
        /// Tooltip of the Temp filter.
        scope_sessions_hint: "Temp: conversations started beside a terminal that is not a saved host. They stay listed, but belong to no host once it closes",
            "临时：在未保存为主机的终端旁开始的对话。终端关闭后仍保留在列表中，但不再归属任何主机";
    }
}

/// The AI chat strings of one language.
#[must_use]
pub fn ai_ux_for(locale: Locale) -> &'static AiUxStrings {
    match locale {
        Locale::English => &ENGLISH_AI_UX,
        Locale::Chinese => &CHINESE_AI_UX,
    }
}

/// Seconds in one calendar day.
const DAY_SECONDS: i64 = 86_400;

/// The offset of the local time zone from UTC at `unix`, in seconds east of UTC.
///
/// A moment the zone cannot place (out of range) is read at UTC.
#[must_use]
pub fn local_offset_secs(unix: u64) -> i32 {
    use chrono::{Local, Offset, TimeZone};
    i64::try_from(unix)
        .ok()
        .and_then(|secs| Local.timestamp_opt(secs, 0).single())
        .map_or(0, |time| time.offset().fix().local_minus_utc())
}

/// The calendar day `unix` falls on at `offset_secs` east of UTC, as days since
/// 1970-01-01, so two moments of one local day share a number.
#[must_use]
pub fn day_number_at(unix: u64, offset_secs: i32) -> i64 {
    let secs = i64::try_from(unix).unwrap_or(i64::MAX - DAY_SECONDS);
    (secs + i64::from(offset_secs)).div_euclid(DAY_SECONDS)
}

/// The local calendar day `unix` falls on, as days since 1970-01-01.
#[must_use]
pub fn local_day_number(unix: u64) -> i64 {
    day_number_at(unix, local_offset_secs(unix))
}

/// `unix` as a full date and time at `offset_secs` east of UTC, in `locale`'s form:
/// "2026-12-15 14:03" or "2026年12月15日 14:03".
#[must_use]
pub fn date_time_at(unix: u64, offset_secs: i32, locale: Locale) -> String {
    use chrono::{Datelike, FixedOffset, TimeZone, Timelike};
    let Some(time) = FixedOffset::east_opt(offset_secs)
        .zip(i64::try_from(unix).ok())
        .and_then(|(zone, secs)| zone.timestamp_opt(secs, 0).single())
    else {
        return String::new();
    };
    let (year, month, day) = (time.year(), time.month(), time.day());
    let (hour, minute) = (time.hour(), time.minute());
    match locale {
        Locale::English => format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}"),
        Locale::Chinese => format!("{year}年{month}月{day}日 {hour:02}:{minute:02}"),
    }
}

/// `unix` as a full date and time in the local time zone.
#[must_use]
pub fn local_date_time(unix: u64, locale: Locale) -> String {
    date_time_at(unix, local_offset_secs(unix), locale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_date_and_time_is_written_in_the_zone_it_is_read_in() {
        // 2023-11-14 22:13:20 UTC.
        let moment = 1_700_000_000;
        assert_eq!(date_time_at(moment, 0, Locale::English), "2023-11-14 22:13");
        // Eight hours east it is already the next morning.
        assert_eq!(
            date_time_at(moment, 8 * 3600, Locale::English),
            "2023-11-15 06:13"
        );
        assert_eq!(
            date_time_at(moment, 8 * 3600, Locale::Chinese),
            "2023年11月15日 06:13"
        );
        // West of UTC it is still the evening before.
        assert_eq!(
            date_time_at(moment, -5 * 3600, Locale::English),
            "2023-11-14 17:13"
        );
        // The local form is the same function at the zone's own offset.
        assert_eq!(
            local_date_time(moment, Locale::English),
            date_time_at(moment, local_offset_secs(moment), Locale::English)
        );
    }

    #[test]
    fn a_local_day_turns_at_local_midnight_not_at_utc_midnight() {
        // 2023-11-14 16:00:00 UTC is midnight of the 15th eight hours east.
        let midnight_east = 1_699_977_600;
        let east = 8 * 3600;
        assert_eq!(
            day_number_at(midnight_east - 1, east) + 1,
            day_number_at(midnight_east, east),
            "one second before local midnight is the day before"
        );
        // At UTC both moments are on the 14th.
        assert_eq!(
            day_number_at(midnight_east - 1, 0),
            day_number_at(midnight_east, 0)
        );
        // West of UTC the day can turn while UTC is still on the day before.
        let midnight_west = 1_699_938_000; // 2023-11-14 05:00 UTC = 00:00 at UTC-5.
        assert_eq!(
            day_number_at(midnight_west - 1, -5 * 3600) + 1,
            day_number_at(midnight_west, -5 * 3600)
        );
        assert_eq!(day_number_at(0, 0), 0);
        assert_eq!(day_number_at(0, -3600), -1, "the epoch's eve west of UTC");
        assert_eq!(
            local_day_number(midnight_east),
            day_number_at(midnight_east, local_offset_secs(midnight_east))
        );
    }
}
