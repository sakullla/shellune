//! Search public settings text only. Never index a field value, host name or credential.

use super::super::appearance::{preset_label, preset_selector};
use super::{Category, ConnectionField, Item, Locale, aliases::aliases, copy};
use crate::app::theme::UiThemePreset;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::view::settings) enum Target {
    Button(&'static str),
    Connection(ConnectionField),
    CjkFont,
    HistoryMin,
    HistoryMax,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::app::view::settings) struct Hit {
    pub item: Item,
    pub detail: Option<Detail>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::app::view::settings) struct Detail {
    pub target: Target,
    pub row: Option<&'static str>,
    label: fn(Locale) -> &'static str,
    terms: &'static str,
}

impl Detail {
    pub fn label(self, locale: Locale) -> &'static str {
        (self.label)(locale)
    }

    fn has_term(self, word: &str) -> bool {
        self.terms.split_whitespace().any(|term| term == word)
    }

    pub fn hint(self, item: Item, locale: Locale) -> &'static str {
        use Target::*;
        let ux = copy::ux_for(locale);
        let monitor = copy::monitor_ux::monitor_ux_for(locale);
        match self.target {
            Button(id) if id.starts_with("settings.theme.preset.") => {
                copy::workbench_ux::workbench_ux_for(locale).theme_preset_hint
            }
            Button("settings.module.monitor.resources") => monitor.settings_resources_hint,
            Button("settings.module.monitor.processes") => monitor.settings_processes_hint,
            Button("settings.module.monitor.ports") => monitor.settings_ports_hint,
            Button("settings.module.monitor.containers") => monitor.settings_containers_hint,
            Button("settings.module.monitor.services") => monitor.settings_services_hint,
            Button("settings.module.monitor.interval.more") => monitor.settings_interval_hint,
            Button("settings.module.monitor.status_pill") => {
                copy::workbench_ux::workbench_ux_for(locale).monitor_pill_toggle_hint
            }
            Button("settings.module.ai") => copy::ai_for(locale).module_ai_hint,
            Button("settings.ai.redact") => {
                copy::terminal_linkage_ux::terminal_linkage_for(locale).settings_redact_hint
            }
            Button("settings.policy.auto_reconnect") => ux.settings_auto_reconnect_hint,
            Button("settings.policy.auto_reconnect.attempts") => {
                ux.settings_auto_reconnect_attempts_hint
            }
            Button("settings.policy.auto_reconnect.delay") => ux.settings_auto_reconnect_delay_hint,
            Button("settings.policy.ssh_profile") => ux.settings_connection_group_security,
            Button("settings.keepalive") => ux.connection_window_hint,
            Connection(ConnectionField::KeepaliveInterval) => ux.settings_keepalive_interval_hint,
            Connection(ConnectionField::KeepaliveMisses) => ux.settings_keepalive_misses_hint,
            Connection(ConnectionField::ConnectTimeout) => ux.settings_connect_timeout_hint,
            HistoryMin | HistoryMax => {
                copy::terminal_ops_ux::terminal_ops_ux_for(locale).settings_history_bounds_desc
            }
            _ => item.hint(locale),
        }
    }
}

/// Keep labels in sync with the real control. A single result may open a more
/// specific control when the query names it, without duplicating every page.
fn details(item: Item) -> Vec<Detail> {
    use Target::*;
    use copy::monitor_ux::monitor_ux_for;
    use copy::terminal_ops_ux::terminal_ops_ux_for;
    use copy::ux_for;

    let entry = |target, row, label, terms| Detail {
        target,
        row,
        label,
        terms,
    };
    match item {
        Item::Theme => vec![
            entry(
                Button(preset_selector(UiThemePreset::Default)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::Default, l),
                "default 默认 自适应 adaptive",
            ),
            entry(
                Button(preset_selector(UiThemePreset::Obsidian)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::Obsidian, l),
                "obsidian 曜石黑",
            ),
            entry(
                Button(preset_selector(UiThemePreset::WarmPaper)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::WarmPaper, l),
                "warm paper 暖纸白",
            ),
            entry(
                Button(preset_selector(UiThemePreset::TokyoNight)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::TokyoNight, l),
                "tokyo night 东京夜",
            ),
            entry(
                Button(preset_selector(UiThemePreset::CatppuccinMocha)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::CatppuccinMocha, l),
                "mocha 摩卡",
            ),
            entry(
                Button(preset_selector(UiThemePreset::CatppuccinLatte)),
                Some("theme-presets"),
                |l| preset_label(UiThemePreset::CatppuccinLatte, l),
                "latte 拿铁",
            ),
        ],
        Item::Policy => vec![
            entry(
                Button("settings.policy.ssh_profile"),
                Some("ssh_profile"),
                |l| copy::security_for(l).ssh_profile_title,
                "profile security modern legacy strict pq 安全策略 现代 兼容 严格",
            ),
            entry(
                Button("settings.policy.auto_reconnect"),
                Some("auto_reconnect"),
                |l| ux_for(l).settings_auto_reconnect,
                "reconnect retry 断线 自动重连 重试",
            ),
            entry(
                Button("settings.policy.auto_reconnect.attempts"),
                Some("auto_reconnect_attempts"),
                |l| ux_for(l).settings_auto_reconnect_attempts,
                "attempts retries count 次数 上限 重连次数 自动重连次数",
            ),
            entry(
                Button("settings.policy.auto_reconnect.delay"),
                Some("auto_reconnect_delay"),
                |l| ux_for(l).settings_auto_reconnect_delay,
                "delay backoff reconnect 重连间隔 延迟 退避",
            ),
            entry(
                Button("settings.keepalive"),
                Some("keepalive"),
                |l| ux_for(l).host_connection_title,
                "keepalive alive 保活",
            ),
            entry(
                Connection(ConnectionField::KeepaliveInterval),
                Some("keepalive-interval"),
                |l| ux_for(l).settings_keepalive_interval,
                "interval 探测间隔",
            ),
            entry(
                Connection(ConnectionField::KeepaliveMisses),
                Some("keepalive-misses"),
                |l| ux_for(l).settings_keepalive_misses,
                "misses unanswered probes keepalive 保活 未响应 探测次数 保活次数",
            ),
            entry(
                Connection(ConnectionField::ConnectTimeout),
                Some("connect-timeout"),
                |l| ux_for(l).settings_connect_timeout,
                "timeout dns 超时",
            ),
        ],
        Item::Monitor => vec![
            entry(
                Button("settings.module.monitor.resources"),
                Some("module-monitor-resources"),
                |l| monitor_ux_for(l).settings_resources_label,
                "resources cpu memory network disk swap 资源 内存 网络 磁盘 负载",
            ),
            entry(
                Button("settings.module.monitor.processes"),
                Some("module-monitor-processes"),
                |l| monitor_ux_for(l).settings_processes_label,
                "process processes pid 进程",
            ),
            entry(
                Button("settings.module.monitor.ports"),
                Some("module-monitor-ports"),
                |l| monitor_ux_for(l).settings_ports_label,
                "port ports tcp udp listening sockets 端口 监听 套接字",
            ),
            entry(
                Button("settings.module.monitor.containers"),
                Some("module-monitor-containers"),
                |l| monitor_ux_for(l).settings_containers_label,
                "containers docker podman 容器",
            ),
            entry(
                Button("settings.module.monitor.services"),
                Some("module-monitor-services"),
                |l| monitor_ux_for(l).settings_services_label,
                "services systemd 服务",
            ),
            entry(
                Button("settings.module.monitor.interval.more"),
                Some("module-monitor-interval"),
                |l| monitor_ux_for(l).settings_interval_label,
                "interval refresh polling sampling 采样 周期 刷新",
            ),
            entry(
                Button("settings.module.monitor.status_pill"),
                Some("module-monitor-status-pill"),
                |l| copy::workbench_ux::workbench_ux_for(l).monitor_pill_toggle_label,
                "status telemetry pill 底栏 状态栏 遥测 胶囊",
            ),
        ],
        Item::Modules => vec![entry(
            Button("settings.module.ai"),
            None,
            |l| copy::ai_for(l).module_ai_label,
            "assistant ai 助手",
        )],
        Item::TerminalLinkage => vec![entry(
            Button("settings.ai.redact"),
            Some("ai-redact"),
            |l| copy::terminal_linkage_ux::terminal_linkage_for(l).settings_redact,
            "privacy redact secrets mask 遮蔽 脱敏 隐私 密钥",
        )],
        Item::FontFamily => vec![entry(
            CjkFont,
            Some("terminal-cjk"),
            |l| ux_for(l).settings_terminal_cjk_font_label,
            "cjk fallback 中文 回退 后备",
        )],
        Item::InlineHistorySuggestions => vec![
            entry(
                HistoryMin,
                Some("history-bounds"),
                |l| terminal_ops_ux_for(l).settings_history_min_label,
                "minimum min 最短 最小",
            ),
            entry(
                HistoryMax,
                Some("history-bounds"),
                |l| terminal_ops_ux_for(l).settings_history_max_label,
                "maximum max 最长 最大",
            ),
        ],
        Item::Clipboard => vec![entry(
            Button("settings.clipboard.right_click"),
            None,
            |l| ux_for(l).settings_right_click_label,
            "right click paste menu 右键 粘贴 菜单",
        )],
        Item::Cursor => vec![entry(
            Button("settings.cursor.blink"),
            None,
            |l| ux_for(l).settings_cursor_blink,
            "blink 闪烁",
        )],
        Item::SessionLogs => vec![entry(
            Button("settings.session_logs.choose"),
            Some("logs-folder"),
            |l| ux_for(l).settings_session_logs_folder,
            "folder directory location path 文件夹 存储 路径 目录",
        )],
        Item::DesktopNotify => vec![entry(
            Button("settings.notify.long"),
            None,
            |l| ux_for(l).settings_notify_long,
            "long threshold duration 长命令 阈值 时长",
        )],
        _ => vec![],
    }
}

const LANGUAGES: [Locale; 2] = [Locale::English, Locale::Chinese];

struct Document {
    item: Item,
    titles: [String; 2],
    keywords: String,
    description: String,
    children: Vec<(Detail, [String; 2])>,
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace(
            [
                '-', '_', '/', '／', '.', ',', '，', '、', ':', '：', '·', '(', ')', '（', '）',
                '&',
            ],
            " ",
        )
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Document {
    fn new(item: Item) -> Self {
        let titles = LANGUAGES.map(|l| normalize(item.label(l)));
        let keywords = LANGUAGES.map(|l| normalize(aliases(item, l))).join(" ");
        let description = LANGUAGES
            .map(|l| {
                let category = item.category().label(l);
                normalize(&format!("{category} {} {}", item.place(l), item.hint(l)))
            })
            .join(" ");
        let children = details(item)
            .into_iter()
            .map(|detail| (detail, LANGUAGES.map(|l| normalize(detail.label(l)))))
            .collect();
        Self {
            item,
            titles,
            keywords,
            description,
            children,
        }
    }

    fn hit(&self, query: &str, words: &[&str]) -> Option<((bool, usize), Hit)> {
        let mut hit = Hit {
            item: self.item,
            detail: None,
        };
        if words.is_empty() {
            return Some(((false, 0), hit));
        }
        // Rank the item independently from the control. Aliases must not
        // displace an exact title simply because a page has more controls.
        let mut score = 0;
        for &word in words {
            score += if self.titles.iter().any(|t| contains(t, word))
                || self.children.iter().any(|(detail, names)| {
                    names.iter().any(|n| contains(n, word)) || detail.has_term(word)
                }) {
                8
            } else if contains(&self.keywords, word) {
                4
            } else if contains(&self.description, word) {
                1
            } else {
                return None;
            };
        }
        let exact = self.titles.iter().any(|t| t == query);
        if !exact {
            hit.detail = self.best_control(query, words);
        }
        Some(((exact, score), hit))
    }

    /// Look at the complete query so “reconnect delay” selects the delay
    /// control regardless of word order. A generic “font” must not select
    /// the more specific CJK fallback just because its name includes “font”.
    fn best_control(&self, query: &str, words: &[&str]) -> Option<Detail> {
        let mut best = None;
        let mut best_score = 0;
        for (detail, names) in &self.children {
            if names.iter().any(|name| name == query) {
                return Some(*detail);
            }
            let mut explicit = false;
            let mut score = 0;
            for &word in words {
                if names.iter().any(|name| contains(name, word)) {
                    score += 1;
                    explicit |= !self.titles.iter().any(|title| contains(title, word));
                }
                if detail.has_term(word) {
                    score += 2;
                    explicit = true;
                }
            }
            if explicit && score > best_score {
                best = Some(*detail);
                best_score = score;
            }
        }
        best
    }
}

fn contains(value: &str, word: &str) -> bool {
    // Do not match “AI” in words such as “failed” or “detail”.
    if word.len() <= 2 && word.is_ascii() {
        value.split_whitespace().any(|term| term == word)
    } else {
        value.contains(word)
    }
}

pub(super) fn find(input: &str) -> Vec<Hit> {
    static INDEX: OnceLock<Vec<Document>> = OnceLock::new();
    let docs = INDEX.get_or_init(|| {
        Category::ALL
            .into_iter()
            .flat_map(|category| {
                // The vault is found where it used to stand, and opens its own page.
                let vault = (category == Category::Security).then_some(Item::KeysAndPassword);
                vault.into_iter().chain(category.items().iter().copied())
            })
            .map(Document::new)
            .collect()
    });
    let query = normalize(input);
    let words = query.split_whitespace().collect::<Vec<_>>();
    let mut hits: Vec<_> = docs
        .iter()
        .filter_map(|doc| doc.hit(&query, &words))
        .collect();
    // Stable ordering retains the category and item order when scores are equal,
    // including the initial unfiltered list.
    hits.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    hits.into_iter().map(|(_, hit)| hit).collect()
}
