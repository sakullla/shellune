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
        /// Live step counter badge during multi-step assistant tool loops.
        tool_step_badge: "Step {step}/{max}", "步骤 {step}/{max}";
        /// Tooltip detail showing latest turn context size alongside cumulative session usage.
        usage_latest_hint: "Latest turn context: {in_latest} in / {out_latest} out · Session cumulative: {detail}",
            "最近一轮上下文：输入 {in_latest} / 输出 {out_latest} · 会话累计：{detail}";
        /// Subtle divider shown in long threads where older messages are outside the sent context window.
        history_cutoff_hint: "Earlier messages above stay local · Last {limit} messages are sent as context",
            "以上更早消息仅保留在本地 · 发送时附带最近 {limit} 条作为上下文";
        /// Tooltip and name of the button that removes one attached context chip.
        chip_remove: "Remove {name}", "移除 {name}";
        /// Tooltip and name of the button that closes a chip's preview.
        chip_preview_close: "Close preview", "关闭预览";
        /// Tooltip and name of the button copying a tool call's input.
        tool_copy_input: "Copy input", "复制输入";
        /// Tooltip and name of the button copying a tool call's result.
        tool_copy_result: "Copy result", "复制结果";
        /// Retries what a storage banner is about: reading or saving the file again.
        storage_retry: "Retry", "重试";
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
        /// Empty page suggestion: attach the active terminal's recent output and ask.
        empty_recent_output: "Ask about the recent terminal output", "附上最近终端输出提问";
        /// The line under it: what is attached.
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
        sidebar_empty_hint: "Start one and it is kept here.", "新建一个对话，它会保存在这里。";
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
