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

mod aliases;
mod index;

pub(super) use index::Hit;
use index::Target;

#[cfg(any(test, feature = "ui-capture"))]
fn matches(_locale: Locale, query: &str) -> Vec<Item> {
    index::find(query).into_iter().map(|hit| hit.item).collect()
}

impl ShelluneView {
    fn settings_results_shown(ai_enabled: bool, query: &str) -> Vec<Hit> {
        let mut results = index::find(query);
        results.retain(|hit| !Self::settings_item_hidden_with(ai_enabled, hit.item));
        results
    }

    /// Target an actual row, including a row far below the first item on a page.
    /// Read the final content position first, then scroll on the next frame so
    /// all anchors in this frame see the same offset.
    pub(super) fn settings_search_row<E: Styled + ParentElement>(
        &self,
        row: E,
        id: &'static str,
    ) -> E {
        if self.settings_nav.reveal_row.get() != Some(id) {
            return row;
        }
        let pending = self.settings_nav.reveal_row.clone();
        let scroll = self.settings_scroll.clone();
        let pad = self.metrics().space(spacing::BASE);
        row.relative().child(
            gpui::canvas(
                move |bounds, window, cx| {
                    let viewport = scroll.bounds();
                    if viewport.size.height <= px(0.0) {
                        return;
                    }
                    let top = bounds.top() - viewport.top() - scroll.offset().y;
                    let view = window.current_view();
                    cx.defer(move |cx| {
                        if pending.get() == Some(id) {
                            pending.set(None);
                            let offset = (top - pad).max(px(0.0));
                            scroll.set_offset(gpui::point(px(0.0), -offset));
                            cx.notify(view);
                        }
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size(px(0.0)),
        )
    }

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
        // The search box of every other page, drawn by the same `field_surface`: here it is
        // a button, and the box it opens takes its place.
        components::search_field(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_PLACEHOLDER))
                .child(components::line_text(label))
                .into_any_element(),
            None,
            Some(shortcut.clone().into()),
            components::ControlState::Resting,
            metrics,
        )
        .cursor_text()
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
        self.settings_nav.search_target = None;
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

    fn choose_settings_result(&mut self, hit: Hit, window: &mut Window, cx: &mut Context<Self>) {
        let item = hit.item;
        self.settings_nav.search_target = Some(hit);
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
        let detail = self
            .settings_nav
            .search_target
            .take()
            .filter(|hit| hit.item == item)
            .and_then(|hit| hit.detail)
            .filter(|_| match item {
                Item::Monitor => self.monitor_prefs.is_enabled(),
                Item::InlineHistorySuggestions => self.inline_history_suggestions_enabled(),
                _ => true,
            });
        if let Some(row) = detail.and_then(|d| d.row) {
            self.settings_pending_reveal.set(false);
            self.settings_pending_reveal_item.set(None);
            self.settings_nav.reveal_row.set(Some(row));
        }
        // Text fields already own a focus handle. Buttons, steppers and segmented
        // choices attach this handle to their actual control when the page redraws.
        let control = |view: &mut Self, id| {
            let handle = cx.focus_handle();
            view.settings_nav.control_focus = Some((id, handle.clone()));
            handle
        };
        let handle = match detail.map(|detail| detail.target) {
            Some(Target::Button(id)) => control(self, id),
            Some(Target::Connection(field)) => self
                .connection_fields
                .get(field)
                .read(cx)
                .focus_handle()
                .clone(),
            Some(Target::CjkFont) => self.terminal_font_picker.cjk_trigger_focus.clone(),
            Some(Target::HistoryMin) => self
                .history_bounds_min_field
                .read(cx)
                .focus_handle()
                .clone(),
            Some(Target::HistoryMax) => self
                .history_bounds_max_field
                .read(cx)
                .focus_handle()
                .clone(),
            None => match item {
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
                Item::InlineHistorySuggestions => {
                    control(self, "settings.inline_history_suggestions")
                }
                Item::PathCompletion => control(self, "settings.path_completion"),
                Item::SessionLogs => control(self, "settings.session_logs.format"),
                Item::Triggers => self.automation_ui.global_focus(),
                Item::Policy => {
                    self.settings_nav.reveal_row.set(Some("keepalive"));
                    control(self, "settings.keepalive")
                }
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
                Item::ExternalMcp => {
                    if let Some(editor) = &self.ext_mcp.editor {
                        editor.name.read(cx).focus_handle().clone()
                    } else {
                        control(self, "settings.ext_mcp.add")
                    }
                }
                Item::Version => control(self, "status.version"),
                Item::Update => control(self, "settings.update.auto"),
            },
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
        if !matches!(
            stroke.key.as_str(),
            "escape" | "up" | "down" | "pageup" | "pagedown" | "enter"
        ) {
            return;
        }
        let results = Self::settings_results_shown(self.ai_enabled, search.field.read(cx).text());
        let selected = search.selected.min(results.len().saturating_sub(1));
        match stroke.key.as_str() {
            "escape" => self.dismiss_settings_search(window, cx),
            "up" | "down" | "pageup" | "pagedown" => {
                let distance = if matches!(stroke.key.as_str(), "pageup" | "pagedown") {
                    search
                        .scroll
                        .bottom_item()
                        .saturating_sub(search.scroll.top_item())
                        .max(1)
                } else {
                    1
                };
                search.selected = if matches!(stroke.key.as_str(), "up" | "pageup") {
                    selected.saturating_sub(distance)
                } else {
                    (selected + distance).min(results.len().saturating_sub(1))
                };
                if !results.is_empty() {
                    search.scroll.scroll_to_item(search.selected);
                }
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
        let results = Self::settings_results_shown(self.ai_enabled, search.field.read(cx).text());
        let count = results.len();
        let marked = search.selected.min(count.saturating_sub(1));
        let summary = match locale {
            Locale::Chinese => format!("共 {count} 项"),
            Locale::English if count == 1 => "1 result".to_owned(),
            Locale::English => format!("{count} results"),
        };
        let keys = match locale {
            Locale::Chinese => "↑ ↓ 选择     Enter 定位     Esc 返回",
            Locale::English => "↑ ↓ Choose     Enter Open     Esc Return",
        };
        let (_, width) = settings_container_widths(f32::from(self.viewport_width), metrics);
        let mut list = div()
            .id("settings.search.results")
            .debug_selector(|| "settings.search.results".to_owned())
            .track_scroll(&search.scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .gap(metrics.scale(spacing::HALF));
        if results.is_empty() {
            let suggestion = match locale {
                Locale::Chinese => "试试更短的中英文关键词，例如“终端 字体”或“SSH timeout”。",
                Locale::English => {
                    "Try a shorter name, such as “terminal font” or “SSH timeout”. Search works in English and Chinese."
                }
            };
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .py(metrics.space(spacing::LOOSE))
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "settings.search.empty".to_owned())
                    .child(components::form_label(
                        copy::ux_for(locale).picker_no_match,
                        metrics,
                    ))
                    .child(components::form_hint(suggestion, metrics)),
            );
        }
        for (index, hit) in results.into_iter().enumerate() {
            let item = hit.item;
            let selected = index == marked;
            let label = hit
                .detail
                .map_or_else(|| item.label(locale), |detail| detail.label(locale));
            let hint = match (item, hit.detail) {
                (Item::Monitor, Some(_)) if !self.monitor_prefs.is_enabled() => match locale {
                    Locale::Chinese => "监控已关闭。打开监控后可以调整此设置。",
                    Locale::English => "Monitor is off. Turn it on to change this setting.",
                },
                (Item::InlineHistorySuggestions, Some(_))
                    if !self.inline_history_suggestions_enabled() =>
                {
                    match locale {
                        Locale::Chinese => "行内历史建议已关闭。开启后可以调整长度范围。",
                        Locale::English => {
                            "Inline suggestions are off. Turn them on to adjust the length range."
                        }
                    }
                }
                (_, Some(detail)) => detail.hint(item, locale),
                _ => item.hint(locale),
            };
            let hover_fill = theme::swatch(palette::SURFACE_HOVER);
            let row = div()
                .id(("settings.search.result", index))
                .debug_selector(move || format!("settings.search.result.{}", item.id()))
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::SNUG))
                .w_full()
                .min_w_0()
                .px(metrics.space(spacing::SNUG))
                .py(metrics.space(spacing::TIGHT))
                .rounded(metrics.radius_medium())
                .bg(if selected {
                    theme::swatch(palette::ACCENT_TINT)
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .when(!selected, |row| row.hover(move |s| s.bg(hover_fill)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_settings_result(hit, window, cx)
                }))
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
                        .gap(metrics.space(spacing::HALF))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(metrics.space(spacing::SNUG))
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .whitespace_normal()
                                        .text_size(metrics.label_size())
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::swatch(if selected {
                                            palette::ACCENT_ON_TINT
                                        } else {
                                            palette::TEXT_PRIMARY
                                        }))
                                        .child(label),
                                )
                                .when(label != item.category().label(locale), |row| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                            .child(item.category().label(locale)),
                                    )
                                }),
                        )
                        .when(!hint.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(hint),
                            )
                        }),
                );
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
                .px(metrics.space(spacing::LOOSE))
                .py(metrics.space(spacing::BASE))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .max_w(width)
                        .mx_auto()
                        .min_w_0()
                        .min_h_0()
                        .gap(metrics.space(spacing::TIGHT))
                        .child(
                            div()
                                .flex()
                                .flex_none()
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
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .gap(metrics.space(spacing::TIGHT))
                                .px(metrics.space(spacing::HAIRLINE))
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .debug_selector(|| "settings.search.summary".to_owned())
                                .child(summary)
                                .child(keys),
                        )
                        .child(div().flex().flex_1().min_h_0().min_w_0().child(list).child(
                            crate::app::scrollbar::bar(
                                "settings.search.scrollbar",
                                search.scroll.clone(),
                            ),
                        )),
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

    #[test]
    fn bilingual_search_combines_words_within_a_setting_and_prefers_titles() {
        for (query, expected) in [
            ("  SSH   保活  ", Item::Policy),
            ("ssh 连接超时", Item::Policy),
            ("Monitor · 容器", Item::Monitor),
            ("mcp 外部", Item::ExternalMcp),
            ("MCP 本地", Item::McpServer),
            ("font 连字", Item::FontLigatures),
            ("terminal 字体 cjk", Item::FontFamily),
            ("line-height", Item::LineHeight),
            ("SSH known_hosts", Item::HostTrust),
            ("backup 还原", Item::ImportBackup),
            ("hotkey", Item::Shortcuts),
            ("webDAV 同步", Item::Sync),
            ("服务", Item::Monitor),
            ("主题", Item::Theme),
        ] {
            let hits = index::find(query);
            assert_eq!(
                hits.first().map(|h| h.item),
                Some(expected),
                "{query:?}: {hits:?}"
            );
            assert_eq!(hits.iter().filter(|h| h.item == expected).count(), 1);
        }
        assert!(index::find("podman catppuccin").is_empty());
        assert_eq!(
            matches(Locale::Chinese, "  "),
            Category::ALL
                .into_iter()
                .flat_map(Category::items)
                .copied()
                .collect::<Vec<_>>()
        );
        // Most rows no longer draw their sentence; the search still reads every one of them.
        for locale in [Locale::English, Locale::Chinese] {
            for item in Category::ALL.into_iter().flat_map(Category::items) {
                for words in [item.label(locale), item.hint(locale)] {
                    assert!(
                        words.is_empty() || matches(locale, words).contains(item),
                        "{item:?} is not found by {words:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn specific_controls_win_over_general_switches_in_either_word_order() {
        for (query, target) in [
            ("SSH 保活", Target::Button("settings.keepalive")),
            (
                "keepalive interval",
                Target::Connection(ConnectionField::KeepaliveInterval),
            ),
            (
                "保活 misses",
                Target::Connection(ConnectionField::KeepaliveMisses),
            ),
            (
                "misses 保活",
                Target::Connection(ConnectionField::KeepaliveMisses),
            ),
            (
                "reconnect delay",
                Target::Button("settings.policy.auto_reconnect.delay"),
            ),
            (
                "attempts reconnect",
                Target::Button("settings.policy.auto_reconnect.attempts"),
            ),
            ("SSH profile", Target::Button("settings.policy.ssh_profile")),
            (
                "monitor refresh",
                Target::Button("settings.module.monitor.interval.more"),
            ),
            (
                "session log 文件夹",
                Target::Button("settings.session_logs.choose"),
            ),
            ("terminal cjk", Target::CjkFont),
        ] {
            let hits = index::find(query);
            assert_eq!(
                hits.first().and_then(|hit| hit.detail).map(|d| d.target),
                Some(target),
                "{query:?}: {hits:?}"
            );
        }
        let font = index::find("字体")
            .into_iter()
            .find(|hit| hit.item == Item::FontFamily)
            .unwrap();
        assert!(font.detail.is_none());
    }

    #[gpui::test]
    async fn a_theme_search_focuses_the_preset_without_changing_appearance(
        cx: &mut TestAppContext,
    ) {
        use super::super::appearance::preset_selector;
        use crate::app::theme::UiThemePreset;

        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(720.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();
        let grid = cx.debug_bounds("settings.theme.presets").unwrap();
        let tiles = UiThemePreset::ALL.map(|preset| {
            let bounds = cx.debug_bounds(preset_selector(preset)).unwrap();
            assert!(bounds.left() >= grid.left() && bounds.right() <= grid.right() + px(0.5));
            assert!(bounds.top() >= grid.top() && bounds.bottom() <= grid.bottom() + px(0.5));
            bounds
        });
        let (rows, remainder) = tiles.as_chunks::<3>();
        assert!(remainder.is_empty());
        for row in rows {
            assert!(row.iter().all(|tile| tile.top() == row[0].top()));
            assert!(row.windows(2).all(|pair| pair[0].right() < pair[1].left()));
        }
        assert!(tiles[2].bottom() < tiles[3].top());

        click(cx, "settings.search.open");
        cx.simulate_input("曜石黑");
        cx.run_until_parked();
        for (key, preset) in [
            ("enter", UiThemePreset::Obsidian),
            ("right", UiThemePreset::WarmPaper),
            ("left", UiThemePreset::Obsidian),
        ] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
            });
            cx.run_until_parked();
            cx.update(|window, app| {
                let v = view.read(app);
                assert!(
                    v.settings_target_focus(preset_selector(preset))
                        .unwrap()
                        .is_focused(window)
                );
                assert_eq!(v.ui_theme_preset, UiThemePreset::Default);
            });
        }
    }

    #[gpui::test]
    async fn a_search_reveals_the_matching_setting_inside_its_page(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(720.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::English);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();
        for (query, selector) in [
            ("SSH 超时", "settings.policy.connect-timeout"),
            ("monitor 服务", "settings.module.monitor.services"),
            ("监控 interval", "settings.module.monitor.interval.more"),
            ("right click 粘贴", "settings.clipboard.right_click"),
        ] {
            click(cx, "settings.search.open");
            cx.simulate_input(query);
            cx.run_until_parked();
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            cx.update(|window, app| {
                let v = view.read(app);
                let focus = if selector == "settings.policy.connect-timeout" {
                    v.connection_fields.timeout.read(app).focus_handle().clone()
                } else {
                    v.settings_target_focus(selector)
                        .unwrap_or_else(|| panic!("{query} did not focus {selector}"))
                };
                assert!(focus.is_focused(window), "{query}: {selector}");
            });
            let control = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"));
            let clip = cx.debug_bounds("settings.scroll").unwrap();
            assert!(
                control.top() >= clip.top() && control.bottom() <= clip.bottom(),
                "{query}: {selector} must be visible: {control:?} in {clip:?}"
            );
            if query == "监控 interval" {
                let before = cx.update(|_, app| view.read(app).monitor_prefs.interval_secs());
                cx.simulate_keystrokes("right");
                cx.run_until_parked();
                assert_eq!(
                    cx.update(|_, app| view.read(app).monitor_prefs.interval_secs()),
                    before + 1
                );
            }
        }
    }

    #[gpui::test]
    async fn search_pages_keep_selection_visible_and_inactive_modules_off(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| ShelluneView::new(cx));
        cx.simulate_resize(size(px(1120.), px(720.)));
        cx.update(|window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::Chinese);
                v.set_monitor_enabled_for_test(false, cx);
                v.select(Destination::Settings, window, cx);
            });
        });
        cx.run_until_parked();
        click(cx, "settings.search.open");
        for key in ["pagedown", "pagedown", "down", "up", "pageup"] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            let (index, item) = cx.update(|_, app| {
                let view = view.read(app);
                let search = view.settings_nav.search.as_ref().unwrap();
                let item =
                    ShelluneView::settings_results_shown(view.ai_enabled, "")[search.selected].item;
                (search.selected, item)
            });
            assert!(index > 0, "{key}: selection should have advanced");
            let viewport = cx.debug_bounds("settings.search.results").unwrap();
            let selector =
                Box::leak(format!("settings.search.result.{}", item.id()).into_boxed_str());
            let row = cx.debug_bounds(selector).unwrap();
            assert!(
                row.top() >= viewport.top() - px(0.5)
                    && row.bottom() <= viewport.bottom() + px(0.5),
                "{key}: {item:?} must remain visible: {row:?} in {viewport:?}"
            );
        }

        cx.simulate_input("monitor docker");
        cx.run_until_parked();
        let selected = cx.debug_bounds("settings.search.result.monitor").unwrap();
        let viewport = cx.debug_bounds("settings.search.results").unwrap();
        assert!(selected.top() >= viewport.top() && selected.bottom() <= viewport.bottom());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.update(|window, app| {
            let view = view.read(app);
            assert!(view.settings_nav.search.is_none());
            assert!(!view.monitor_prefs.is_enabled());
            assert!(
                view.settings_target_focus("settings.module.monitor")
                    .unwrap()
                    .is_focused(window)
            );
        });
        assert!(
            cx.debug_bounds("settings.module.monitor.containers")
                .is_none()
        );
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
        cx.update(|window, app| {
            let v = view.read(app);
            assert!(
                v.settings_target_focus("settings.zoom")
                    .unwrap()
                    .is_focused(window)
            );
            assert_eq!(v.workspace.zoom(), Zoom::Regular);
        });

        // Navigate to the terminal font stepper using the Chinese search terms.
        cx.update(|_window, app| {
            view.update(app, |v, cx| {
                v.workspace.set_locale(Locale::Chinese);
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
        let results = matches(Locale::Chinese, "字体");
        let font_size = results
            .iter()
            .position(|item| *item == Item::FontSize)
            .unwrap();
        assert_eq!(
            results[0],
            Item::FontFamily,
            "an actual font title ranks before aliases"
        );
        assert!(font_size > 0);
        for _ in 0..font_size {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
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
