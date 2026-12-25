use super::*;
use crate::app::text_field::TextField;
use gpui::{Entity, FocusHandle, KeyDownEvent, ScrollHandle};

pub(super) struct SettingsSearch {
    field: Entity<TextField>,
    query: String,
    selected: usize,
    scroll: ScrollHandle,
    return_focus: FocusHandle,
    return_offset: gpui::Point<gpui::Pixels>,
    cancel_focus: FocusHandle,
    _leave_page: gpui::Subscription,
}

impl SettingsSearch {
    pub(super) fn field_focused(&self, window: &Window, cx: &App) -> bool {
        self.field.read(cx).focus_handle().is_focused(window)
    }
}

fn title(locale: Locale) -> &'static str {
    match locale {
        Locale::Chinese => "搜索设置",
        Locale::English => "Search settings",
    }
}

fn matches(locale: Locale, query: &str) -> Vec<Item> {
    let query = query.trim().to_lowercase();
    Category::ALL
        .into_iter()
        .flat_map(Category::items)
        .copied()
        .filter(|item| {
            let aliases = match (item, locale) {
                (Item::Theme, Locale::Chinese) => {
                    "主题 外观 深色 浅色 联动 预设 曜石黑 暖纸白 东京夜 摩卡 拿铁"
                }
                (Item::Theme, Locale::English) => {
                    "theme appearance dark light preset obsidian warm paper tokyo night catppuccin mocha latte"
                }
                (Item::UiDensity, Locale::Chinese) => {
                    "密度 界面密度 紧凑 标准 宽松 自动 缩放 dpi 适配 布局"
                }
                (Item::UiDensity, Locale::English) => {
                    "density interface density compact regular comfortable auto dpi adaptive layout"
                }
                (Item::TextSize | Item::FontSize, Locale::Chinese) => "字号 字体 字体大小",
                (Item::TextSize | Item::FontSize, Locale::English) => "font size text size",
                (Item::TerminalPadding, Locale::Chinese) => {
                    "终端 内边距 边距 留白 紧凑 标准 宽松 网格"
                }
                (Item::TerminalPadding, Locale::English) => {
                    "terminal padding margin spacing compact regular relaxed grid"
                }
                (Item::FontFamily, Locale::Chinese) => {
                    "字体 等宽 编程字体 本机字体 系统字体 nerd font cjk 回退"
                }
                (Item::FontFamily, Locale::English) => {
                    "font family monospace nerd font cjk fallback installed system font"
                }
                (Item::FontLigatures, Locale::Chinese) => "连字 字体连字 排版 字体",
                (Item::FontLigatures, Locale::English) => {
                    "ligatures font ligatures typography -> != =>"
                }
                (Item::LineHeight, Locale::Chinese) => "行高 行距",
                (Item::LineHeight, Locale::English) => "line height row spacing",
                (Item::Cursor, Locale::Chinese) => "光标 闪烁 块状 竖线 下划线",
                (Item::Cursor, Locale::English) => "cursor block beam underline blink",
                (Item::Scrollback, Locale::Chinese) => "回滚 缓冲 历史 行数",
                (Item::Scrollback, Locale::English) => "scrollback history buffer lines",
                (Item::Clipboard, Locale::Chinese) => "划词 复制 剪贴板 右键 粘贴",
                (Item::Clipboard, Locale::English) => "copy on select clipboard right click paste",
                (Item::Highlight, Locale::Chinese) => {
                    "高亮 自定义 关键词 正则 规则 颜色 导入 导出 语义色"
                }
                (Item::Highlight, Locale::English) => {
                    "highlight custom keyword regex rules color import export"
                }
                (Item::ShellIntegration, Locale::Chinese) => {
                    "集成 命令块 钩子 zsh bash fish powershell"
                }
                (Item::ShellIntegration, Locale::English) => {
                    "integration command blocks hooks osc 133 zsh bash fish powershell"
                }
                (Item::ExternalEditor, Locale::Chinese) => {
                    "编辑器 外部编辑器 打开 路径 文件 链接 vscode code"
                }
                (Item::ExternalEditor, Locale::English) => {
                    "editor external editor open path file link vscode code"
                }
                (Item::CommandHistory, Locale::Chinese) => {
                    "跨会话 命令历史 历史记录 浮层 面板 开关"
                }
                (Item::CommandHistory, Locale::English) => {
                    "cross-session command history modal overlay browser toggle"
                }
                (Item::InlineHistorySuggestions, Locale::Chinese) => {
                    "行内 幽灵 历史建议 历史补全 提示 长度 范围 最小 最大"
                }
                (Item::InlineHistorySuggestions, Locale::English) => {
                    "inline ghost history suggestion suggestions completion hint length min max bounds"
                }
                (Item::PathCompletion, Locale::Chinese) => {
                    "异步 路径补全 自动补全 弹窗 提示 目录 文件 sftp"
                }
                (Item::PathCompletion, Locale::English) => {
                    "async path completion popup ghost folder file sftp"
                }
                (Item::SessionLogs, Locale::Chinese) => {
                    "会话日志 日志 录制 目录 存储 路径 格式 纯文本 原始 ansi"
                }
                (Item::SessionLogs, Locale::English) => {
                    "session log logs recording directory folder path format plain raw ansi"
                }
                (Item::Scheme, Locale::Chinese) => {
                    "主题 配色 catppuccin tokyo night dracula nord solarized gruvbox"
                }
                (Item::Scheme, Locale::English) => {
                    "theme palette catppuccin tokyo night dracula nord solarized gruvbox"
                }
                (Item::Policy, Locale::Chinese) => "保活 超时 自动重连 ssh 安全策略",
                (Item::Policy, Locale::English) => {
                    "keepalive timeout reconnect ssh security profile"
                }
                (Item::Monitor, Locale::Chinese) => {
                    "监控 系统监控 远程监控 本地监控 资源 进程 端口 监听 容器 docker podman 服务 systemd 刷新间隔 采样 底栏 遥测 胶囊"
                }
                (Item::Monitor, Locale::English) => {
                    "monitor system remote local monitoring resources cpu memory disk network processes ports listening containers docker podman services systemd refresh interval telemetry status bar pill"
                }
                (Item::Modules, Locale::Chinese) => "模块 运维手册 笔记 runbook ai 助手",
                (Item::Modules, Locale::English) => "modules runbook runbooks notes ai assistant",
                (Item::AiProviders, Locale::Chinese) => "ai 模型 提供方 api key",
                (Item::AiRules, Locale::Chinese) => "ai 规则 提示词 快捷指令 斜杠",
                (Item::AiProviders, Locale::English) => "ai model provider api key",
                (Item::AiRules, Locale::English) => "ai rules prompt slash shortcuts",
                (Item::ToolPermissions, Locale::Chinese) => {
                    "权限 授权 审批 允许 拒绝 命令 列表 ai mcp 工具"
                }
                (Item::ToolPermissions, Locale::English) => {
                    "permissions authorization approval allow deny list command ai mcp tool policy"
                }
                (Item::TerminalLinkage, Locale::Chinese) => {
                    "终端 联动 失败 命令 解释 修复 遮蔽 脱敏 密钥 隐私 ai"
                }
                (Item::TerminalLinkage, Locale::English) => {
                    "terminal linkage failed command explain fix redact secrets privacy ai"
                }
                (Item::McpServer, Locale::Chinese) => {
                    "本地 mcp 服务器 回环 令牌 端口 stdio http 审计 claude cursor zed codex"
                }
                (Item::McpServer, Locale::English) => {
                    "local mcp server loopback token port stdio http audit claude cursor zed codex"
                }
                (Item::ExternalMcp, Locale::Chinese) => {
                    "外部 mcp 客户端 第三方 工具 服务 stdio streamable http 保险库"
                }
                (Item::ExternalMcp, Locale::English) => {
                    "external mcp client clients servers third-party tools stdio streamable http vault"
                }
                (Item::Sync, Locale::Chinese) => "同步 webdav 云同步",
                (Item::Sync, Locale::English) => "sync webdav cloud",
                _ => "",
            };
            [
                item.label(locale),
                item.hint(locale),
                item.category().label(locale),
                aliases,
            ]
            .iter()
            .any(|value| value.to_lowercase().contains(&query))
        })
        .collect()
}

impl ShelluneView {
    pub(in crate::app::view) fn settings_target_focus(&self, id: &str) -> Option<FocusHandle> {
        self.settings_nav
            .control_focus
            .as_ref()
            .filter(|(target, _)| *target == id)
            .map(|(_, focus)| focus.clone())
    }

    pub(super) fn settings_search_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = title(self.workspace.locale());
        let metrics = self.metrics();
        let shortcut = keymap::keystroke_label(
            if self.keymap.platform() == crate::app::Platform::MacOs {
                "cmd-f"
            } else {
                "ctrl-f"
            },
            self.keymap.platform(),
        );
        components::field_frame(components::ControlState::Resting, metrics)
            .w_full()
            .cursor_text()
            .hover(|style| style.border_color(theme::swatch(palette::BORDER_STRONG)))
            .child(crate::app::icons::icon(
                Icon::Search,
                metrics.small_icon_size(),
                theme::swatch(palette::TEXT_MUTED),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PLACEHOLDER))
                    .child(components::line_text(label)),
            )
            .child(components::kbd(
                SharedString::from(shortcut.clone()),
                metrics,
            ))
            .id("settings.search.open")
            .debug_selector(|| "settings.search.open".to_owned())
            .tooltip(components::tooltip(format!("{label} ({shortcut})")))
            // A pointer press should remember the previously focused control.
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .on_click(cx.listener(|view, _, window, cx| view.open_settings_search(window, cx)))
    }

    pub(super) fn settings_search_button_compact(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = title(self.workspace.locale());
        let metrics = self.metrics();
        let shortcut = keymap::keystroke_label(
            if self.keymap.platform() == crate::app::Platform::MacOs {
                "cmd-f"
            } else {
                "ctrl-f"
            },
            self.keymap.platform(),
        );
        components::icon_only_button(Icon::Search, metrics)
            .border_1()
            .border_color(theme::swatch(palette::BORDER))
            .bg(theme::swatch(palette::SURFACE))
            .id("settings.search.open")
            .debug_selector(|| "settings.search.open".to_owned())
            .tooltip(components::tooltip(format!("{label} ({shortcut})")))
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .on_click(cx.listener(|view, _, window, cx| view.open_settings_search(window, cx)))
    }

    fn open_settings_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_font_picker.close();
        if let Some(search) = &self.settings_nav.search {
            window.focus(search.field.read(cx).focus_handle());
            return;
        }
        let label = title(self.workspace.locale());
        let field = cx.new(|cx| {
            let mut field = TextField::new(label, cx);
            field.set_leading_icon(Icon::Search, cx);
            field.set_clearable(true, cx);
            field
        });
        cx.observe(&field, |view, field, cx| {
            if let Some(search) = &mut view.settings_nav.search {
                let query = field.read(cx).text();
                if query != search.query {
                    search.query = query.to_owned();
                    search.selected = 0;
                    search.scroll.scroll_to_top_of_item(0);
                    cx.notify();
                }
            }
        })
        .detach();
        let previous = window
            .focused(cx)
            .unwrap_or_else(|| self.destination_focus(Destination::Settings).clone());
        let leave_page = cx.on_focus_out(
            self.destination_focus(Destination::Settings),
            window,
            |view, _, _, cx| {
                if view.workspace.destination() != Destination::Settings
                    && view.settings_nav.search.take().is_some()
                {
                    cx.notify();
                }
            },
        );
        window.focus(field.read(cx).focus_handle());
        self.settings_nav.search = Some(SettingsSearch {
            field,
            query: String::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            return_focus: previous,
            return_offset: self.settings_scroll.offset(),
            cancel_focus: cx.focus_handle(),
            _leave_page: leave_page,
        });
        cx.notify();
    }

    fn dismiss_settings_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = self.settings_nav.search.take() {
            self.settings_pending_reveal.set(false);
            self.settings_scroll.set_offset(search.return_offset);
            window.focus(&search.return_focus);
            cx.notify();
        }
    }

    fn choose_settings_result(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_ai_provider_editor_focus(window, cx);
        if self
            .ai_provider_editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty(cx))
        {
            self.dismiss_settings_search(window, cx);
        }
        if !self.request_ai_provider_editor_leave(
            super::super::ai::AiProviderLeaveIntent::SettingsSearch(item),
            cx,
        ) {
            return;
        }
        self.choose_settings_result_now(item, window, cx);
    }

    pub(in crate::app::view) fn choose_settings_result_now(
        &mut self,
        item: Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_nav.search = None;
        self.settings_nav.control_focus = None;
        self.terminal_font_picker.close();
        let category = item.category();
        let index = category
            .items()
            .iter()
            .position(|candidate| *candidate == item)
            .unwrap();
        self.settings_select_item(category, index, cx);
        self.settings_nav.highlighted_item = Some(item);
        // Text fields already own a focus handle. Buttons, steppers and segmented
        // choices attach this handle to their actual control when the page redraws.
        let control = |view: &mut Self, id| {
            let handle = cx.focus_handle();
            view.settings_nav.control_focus = Some((id, handle.clone()));
            handle
        };
        let handle = match item {
            Item::Shortcuts => self.keys_search.read(cx).focus_handle().clone(),
            Item::HostTrust => self.settings_trust_field_focus(cx),
            Item::KeysAndPassword if !self.vault_locked() => self.security_search_focus(cx),
            Item::Sync => self.settings_sync_url_focus(cx),
            Item::Theme => control(self, "settings.theme"),
            Item::Language => control(self, "settings.language"),
            Item::UiDensity => control(self, "settings.density"),
            Item::TextSize => control(self, "settings.zoom"),
            Item::Motion => control(self, "settings.motion"),
            Item::OsIcons => control(self, "settings.os_icons"),
            Item::Scheme => control(self, "settings.scheme"),
            Item::TerminalPadding => control(self, "settings.terminal.padding"),
            Item::FontFamily => self.terminal_font_picker.primary_trigger_focus.clone(),
            Item::FontLigatures => self.terminal_ligatures_focus.clone(),
            Item::FontSize => control(self, "settings.font.more"),
            Item::LineHeight => control(self, "settings.line_height.more"),
            Item::Cursor => control(self, "settings.cursor.shape"),
            Item::Scrollback => self
                .terminal_scrollback_field
                .read(cx)
                .focus_handle()
                .clone(),
            Item::Clipboard => control(self, "settings.clipboard.copy_on_select"),
            Item::DefaultShell => control(self, "settings.shell"),
            Item::Highlight => control(self, "settings.highlight"),
            Item::ShellIntegration => control(self, "settings.shell_integration"),
            Item::ExternalEditor => self.external_editor_field.read(cx).focus_handle().clone(),
            Item::CommandHistory => control(self, "settings.command_history"),
            Item::InlineHistorySuggestions => control(self, "settings.inline_history_suggestions"),
            Item::PathCompletion => control(self, "settings.path_completion"),
            Item::SessionLogs => control(self, "settings.session_logs.format"),
            Item::Triggers => self.automation_ui.global_focus(),
            Item::Policy => control(self, "settings.keepalive"),
            Item::Monitor => control(self, "settings.module.monitor"),
            Item::KeysAndPassword => control(self, "security.locked.unlock"),
            Item::Lock => control(self, "security.lock.biometric"),
            Item::BellNotice => control(self, "settings.notice.bell"),
            Item::FinishedNotice => control(self, "settings.notice.finished"),
            Item::DesktopNotify => control(self, "settings.notify.program"),
            Item::HostsFile => control(self, "settings.paths"),
            Item::Import => control(self, "settings.import"),
            Item::ExportBackup => control(self, "settings.backup.export"),
            Item::ImportBackup => control(self, "settings.backup.import"),
            Item::Modules => control(self, "settings.module.notes"),
            Item::AiProviders => control(self, "settings.ai.add"),
            Item::AiRules => self
                .ai_panel
                .settings_global_rule
                .as_ref()
                .map(|area| area.read(cx).focus_handle().clone())
                .unwrap_or_else(|| self.ai_rule_entry_focus(0, cx)),
            Item::ToolPermissions => {
                control(self, super::super::tool_policy::TOOL_POLICY_FIRST_CONTROL)
            }
            Item::TerminalLinkage => control(self, "settings.ai.failure_hint"),
            Item::McpServer => control(self, "settings.mcp.enabled"),
            Item::ExternalMcp => control(self, "settings.ext_mcp.add"),
            Item::Version => control(self, "status.version"),
            Item::Update => control(self, "settings.update.auto"),
        };
        window.focus(&handle);
        cx.notify();
    }

    pub(super) fn settings_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_capture.is_some() {
            return;
        }
        let stroke = &event.keystroke;
        let modifiers = &stroke.modifiers;
        if event.is_held && stroke.key == "enter" && self.settings_nav.consume_search_enter_release
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if !event.is_held {
            self.settings_nav.consume_search_enter_release = false;
        }
        if modifiers.secondary() && modifiers.number_of_modifiers() == 1 && stroke.key == "f" {
            self.open_settings_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.settings_nav.search.is_none()
            && self.terminal_font_picker_handle_key(event, window, cx)
        {
            return;
        }
        let Some(search) = &mut self.settings_nav.search else {
            return;
        };
        if stroke.key == "tab" && !modifiers.control && !modifiers.alt && !modifiers.platform {
            let target = if search.cancel_focus.is_focused(window) {
                search.field.read(cx).focus_handle()
            } else {
                &search.cancel_focus
            };
            window.focus(target);
            cx.stop_propagation();
            return;
        }
        if modifiers.modified() {
            return;
        }
        let results = Self::settings_results_shown(
            self.ai_enabled,
            matches(self.workspace.locale(), search.field.read(cx).text()),
        );
        let selected = search.selected.min(results.len().saturating_sub(1));
        match stroke.key.as_str() {
            "escape" => self.dismiss_settings_search(window, cx),
            "up" | "down" => {
                search.selected = if stroke.key == "up" {
                    selected.saturating_sub(1)
                } else {
                    (selected + 1).min(results.len().saturating_sub(1))
                };
                search.scroll.scroll_to_item(search.selected);
                cx.notify();
            }
            "enter" => {
                if search.cancel_focus.is_focused(window) {
                    self.dismiss_settings_search(window, cx);
                    self.settings_nav.consume_search_enter_release = true;
                } else if let Some(item) = results.get(selected) {
                    self.choose_settings_result(*item, window, cx);
                    self.settings_nav.consume_search_enter_release = true;
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn settings_search_results(&self, cx: &mut Context<Self>) -> Option<Div> {
        let search = self.settings_nav.search.as_ref()?;
        let locale = self.workspace.locale();
        let metrics = self.metrics();
        search
            .field
            .update(cx, |field, cx| field.set_placeholder(title(locale), cx));
        let results = Self::settings_results_shown(
            self.ai_enabled,
            matches(locale, search.field.read(cx).text()),
        );
        let marked = search.selected.min(results.len().saturating_sub(1));
        let mut list = div()
            .id("settings.search.results")
            .track_scroll(&search.scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HALF));
        if results.is_empty() {
            list = list.child(
                components::form_hint(copy::ux_for(locale).picker_no_match, metrics)
                    .debug_selector(|| "settings.search.empty".to_owned()),
            );
        }
        for (index, item) in results.into_iter().enumerate() {
            let selected = index == marked;
            let hint = item.hint(locale);
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let row = div()
                .id(("settings.search.result", index))
                .debug_selector(move || format!("settings.search.result.{}", item.id()))
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::SNUG))
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_medium())
                .border_1()
                .border_color(if selected {
                    theme::swatch(palette::ACCENT)
                } else {
                    theme::clear()
                })
                .bg(if selected {
                    theme::swatch(palette::ACCENT_TINT)
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .when(!selected, |row| row.hover(move |s| s.bg(hover_fill)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_settings_result(item, window, cx)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.scale(spacing::SNUG))
                        .child(crate::app::icons::icon(
                            item.category().icon(),
                            metrics.icon_size(),
                            theme::swatch(if selected {
                                palette::ACCENT_ON_TINT
                            } else {
                                palette::TEXT_MUTED
                            }),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(metrics.scale(spacing::HAIRLINE))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(metrics.label_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(if selected {
                                            palette::ACCENT_ON_TINT
                                        } else {
                                            palette::TEXT_PRIMARY
                                        }))
                                        .child(item.label(locale)),
                                )
                                .when(!hint.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(if selected {
                                                palette::ACCENT_ON_TINT
                                            } else {
                                                palette::TEXT_MUTED
                                            }))
                                            .child(hint),
                                    )
                                }),
                        ),
                )
                .child(components::tag(item.category().label(locale), metrics));
            list = list.child(row);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .on_action(cx.listener(
                    |view, _: &crate::app::actions::DismissNotice, window, cx| {
                        view.dismiss_settings_search(window, cx);
                    },
                ))
                .flex()
                .flex_col()
                .min_w_0()
                .min_h_0()
                .bg(theme::swatch(palette::CANVAS))
                .px(metrics.scale(spacing::LOOSE))
                .py(metrics.scale(spacing::LOOSE))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .max_w(metrics.scale(SECTIONS_MAX_WIDTH))
                        .mx_auto()
                        .min_w_0()
                        .min_h_0()
                        .gap(metrics.scale(spacing::BASE))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(metrics.scale(spacing::TIGHT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .debug_selector(|| "settings.search.input".to_owned())
                                        .child(search.field.clone()),
                                )
                                .child(
                                    components::compact_button(
                                        self.strings().host_cancel,
                                        components::Variant::Secondary,
                                        metrics,
                                    )
                                    .id("settings.search.cancel")
                                    .track_focus(&search.cancel_focus)
                                    .focus(super::super::files_focus_ring)
                                    .debug_selector(|| "settings.search.cancel".to_owned())
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.dismiss_settings_search(window, cx)
                                        },
                                    )),
                                ),
                        )
                        .child(list),
                ),
        )
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_settings_item_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_search(window, cx);
        let query = match self.workspace.locale() {
            Locale::English => "font",
            Locale::Chinese => "字体",
        };
        if let Some(search) = &self.settings_nav.search {
            search
                .field
                .update(cx, |field, cx| field.set_text(query, cx));
        }
    }

    #[cfg(feature = "ui-capture")]
    pub(crate) fn capture_settings_font_results_ready(&self, cx: &App) -> bool {
        self.settings_nav.search.as_ref().is_some_and(|search| {
            let text = search.field.read(cx).text();
            let rows = matches(self.workspace.locale(), text);
            !text.is_empty() && rows.contains(&Item::TextSize) && rows.contains(&Item::FontSize)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    #[test]
    fn workspace_ux_settings_matches_names_hints_categories_and_local_font_terms() {
        for (locale, query) in [(Locale::English, " FONT "), (Locale::Chinese, "字体")] {
            let found = matches(locale, query);
            assert!(found.contains(&Item::TextSize), "{locale:?}: {found:?}");
            assert!(found.contains(&Item::FontSize), "{locale:?}: {found:?}");
            assert!(found.contains(&Item::FontFamily), "{locale:?}: {found:?}");
            assert!(matches(locale, Item::Motion.hint(locale)).contains(&Item::Motion));
            assert!(matches(locale, Category::Connection.label(locale)).contains(&Item::Policy));
        }
        assert!(matches(Locale::English, "Tokyo Night").contains(&Item::Scheme));
        assert!(matches(Locale::English, "cursor").contains(&Item::Cursor));
        assert!(matches(Locale::Chinese, "回滚").contains(&Item::Scrollback));
        assert!(matches(Locale::Chinese, "划词").contains(&Item::Clipboard));
        assert!(matches(Locale::English, "monitor").contains(&Item::Monitor));
        assert!(matches(Locale::English, "docker").contains(&Item::Monitor));
        assert!(matches(Locale::English, "services").contains(&Item::Monitor));
        assert!(matches(Locale::English, "ports").contains(&Item::Monitor));
        assert!(matches(Locale::English, "telemetry").contains(&Item::Monitor));
        assert!(matches(Locale::Chinese, "监控").contains(&Item::Monitor));
        assert!(matches(Locale::Chinese, "容器").contains(&Item::Monitor));
        assert!(matches(Locale::Chinese, "服务").contains(&Item::Monitor));
        assert!(matches(Locale::Chinese, "日志").contains(&Item::SessionLogs));
        assert!(matches(Locale::English, "session log").contains(&Item::SessionLogs));
        assert!(matches(Locale::English, "command history").contains(&Item::CommandHistory));
        assert!(matches(Locale::Chinese, "路径补全").contains(&Item::PathCompletion));
        assert!(matches(Locale::English, "local mcp").contains(&Item::McpServer));
        assert!(matches(Locale::English, "external mcp").contains(&Item::ExternalMcp));
        assert!(matches(Locale::Chinese, "本地 mcp").contains(&Item::McpServer));
        assert!(matches(Locale::Chinese, "外部 mcp").contains(&Item::ExternalMcp));
        assert!(matches(Locale::English, "density").contains(&Item::UiDensity));
        assert!(matches(Locale::Chinese, "密度").contains(&Item::UiDensity));
        assert!(matches(Locale::English, "padding").contains(&Item::TerminalPadding));
        assert!(matches(Locale::Chinese, "内边距").contains(&Item::TerminalPadding));
    }

    #[gpui::test]
    async fn settings_search_finds_focuses_and_steps_density_and_terminal_padding(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1440.), px(900.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();

        // Search "density" -> choose UiDensity -> focused on settings.density -> Right arrow steps Auto -> Compact.
        click(cx, "settings.search.open");
        cx.simulate_input("density");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings.search.result.ui-density")
                .is_some()
        );
        click(cx, "settings.search.result.ui-density");
        cx.update(|window, app| {
            let v = view.read(app);
            assert_eq!(v.settings_nav.current(), Item::UiDensity);
            assert!(
                v.settings_target_focus("settings.density")
                    .unwrap()
                    .is_focused(window)
            );
            assert_eq!(v.workspace.ui_density(), UiDensity::Auto);
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).workspace.ui_density()),
            UiDensity::Compact
        );

        // Search "内边距" in Chinese -> choose TerminalPadding -> focused on settings.terminal.padding -> Right arrow steps Regular -> Relaxed.
        cx.update(|_, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::Chinese);
                cx.notify();
            });
        });
        cx.run_until_parked();
        click(cx, "settings.search.open");
        cx.simulate_input("内边距");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings.search.result.terminal-padding")
                .is_some()
        );
        click(cx, "settings.search.result.terminal-padding");
        cx.update(|window, app| {
            let v = view.read(app);
            assert_eq!(v.settings_nav.current(), Item::TerminalPadding);
            assert!(
                v.settings_target_focus("settings.terminal.padding")
                    .unwrap()
                    .is_focused(window)
            );
            assert_eq!(
                v.terminal_padding_for_test(),
                terminal::TerminalPadding::Regular
            );
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).terminal_padding_for_test()),
            terminal::TerminalPadding::Relaxed
        );
    }

    #[gpui::test]
    async fn workspace_ux_settings_search_navigation_cancel_and_pointer_selection(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(720.)));
        cx.update(|_, app| {
            app.bind_keys(crate::app::key_bindings(crate::app::Platform::current()))
        });
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.select(Destination::Settings, window, cx);
                v.settings_select_item(Category::Keys, 0, cx);
                window.focus(v.keys_search.read(cx).focus_handle());
            })
        });
        cx.run_until_parked();
        let origin = cx.update(|_, app| view.read(app).settings_scroll.offset());
        let key = if crate::app::nav::Platform::current() == crate::app::nav::Platform::MacOs {
            "cmd-f"
        } else {
            "ctrl-f"
        };
        cx.simulate_keystrokes(key);
        cx.simulate_input("zzznomatches");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings.search.empty").is_some());
        cx.simulate_keystrokes("enter escape");
        cx.run_until_parked();
        cx.update(|window, app| {
            let v = view.read(app);
            assert!(v.settings_nav.search.is_none());
            assert_eq!(v.settings_nav.current(), Item::Shortcuts);
            assert!(v.keys_search.read(app).focus_handle().is_focused(window));
            assert_eq!(v.settings_scroll.offset(), origin);
        });
        cx.simulate_keystrokes(key);
        cx.simulate_input("font");
        cx.run_until_parked();
        click(cx, "settings.search.result.text-size");
        let zoom = cx.update(|window, app| {
            let v = view.read(app);
            assert!(
                v.settings_target_focus("settings.zoom")
                    .unwrap()
                    .is_focused(window)
            );
            v.workspace.zoom()
        });
        cx.simulate_keystrokes(if zoom == Zoom::Comfortable {
            "left"
        } else {
            "right"
        });
        cx.run_until_parked();
        assert_ne!(cx.update(|_, app| view.read(app).workspace.zoom()), zoom);

        // Resize to narrow Chinese + Comfortable and navigate via keyboard to the real font stepper.
        cx.simulate_resize(size(px(720.), px(480.)));
        cx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::Chinese);
                v.workspace.set_zoom(Zoom::Comfortable);
                cx.notify();
            })
        });
        cx.run_until_parked();
        click(cx, "settings.search.open");
        let font = cx.update(|_, app| view.read(app).workspace.local_font_size());
        cx.simulate_input("字体");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("settings.search.result.text-size")
                .is_some()
        );
        assert!(
            cx.debug_bounds("settings.search.result.font-size")
                .is_some()
        );
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        let control = cx.debug_bounds("settings.font.more").expect("font stepper");
        let clip = cx
            .debug_bounds("settings.scroll")
            .expect("settings viewport");
        assert!(
            control.origin.y >= clip.origin.y && control.bottom() <= clip.bottom(),
            "the focused stepper must be visible: {control:?} in {clip:?}"
        );
        cx.update(|window, app| {
            let v = view.read(app);
            assert_eq!(v.settings_nav.current(), Item::FontSize);
            assert!(
                v.settings_target_focus("settings.font.more")
                    .unwrap()
                    .is_focused(window)
            );
            assert_eq!(v.workspace.local_font_size(), font);
        });
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, app| view.read(app).workspace.local_font_size()),
            font + 1.
        );
    }
}
