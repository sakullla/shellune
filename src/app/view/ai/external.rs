//! The counts in the composer honor the same permissions as model requests.
//! A server's connection and its eligibility in this conversation are separate.

use super::*;
use crate::app::mcp_client::ExternalMcpServerStatus as ServerStatus;
use shellune_core::tool_policy::ExternalMcpGrant;
use shellune_storage::ExternalMcpServerConfig;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AvailableTools {
    servers: usize,
    tools: usize,
    issues: usize,
}

fn allowed_count(server: &ExternalMcpServerConfig, status: &ServerStatus) -> usize {
    status
        .connected_tools()
        .iter()
        .filter(|tool| server.grant_for_tool(&tool.name) != ExternalMcpGrant::Never)
        .count()
}

fn inspector_switch(id: String, on: bool, label: &'static str, metrics: Metrics) -> Stateful<Div> {
    div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id.clone())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(metrics.control_height())
        .px(metrics.space(spacing::HALF))
        .rounded(metrics.radius_small())
        .cursor_pointer()
        .tab_stop(true)
        .focusable()
        .focus(|s| s.bg(theme::swatch(palette::ACCENT_TINT)))
        .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
        .tooltip(components::tooltip(label))
        .child(components::switch(on, metrics))
}

impl ShelluneView {
    fn ai_server_muted(&self, conversation: &str, id: ExternalMcpServerId) -> bool {
        self.ai_ext_mcp_muted_servers
            .get(conversation)
            .is_some_and(|ids| ids.contains(&id))
    }

    fn ai_available_tools(&self, conversation: &str) -> AvailableTools {
        let mut available = AvailableTools::default();
        if !self.ai_assistant_mode_for(conversation)
            || self.ai_ext_mcp_session_disabled.contains(conversation)
        {
            return available;
        }
        for server in self.ext_mcp.library.servers() {
            if !server.enabled || self.ai_server_muted(conversation, server.id) {
                continue;
            }
            let Some(status) = self.ext_mcp.runtime(server.id).map(|s| &s.status) else {
                continue;
            };
            match status {
                ServerStatus::Connected { .. } => {
                    let allowed = allowed_count(server, status);
                    available.tools += allowed;
                    available.servers += usize::from(allowed > 0);
                }
                ServerStatus::Error { .. } | ServerStatus::VaultLocked => available.issues += 1,
                _ => {}
            }
        }
        available
    }

    #[cfg(test)]
    pub(crate) fn ai_available_external_tools_for_test(&self) -> usize {
        self.ai_available_tools(&self.ai_conversation_id()).tools
    }

    pub(super) fn ai_ext_mcp_status_button(
        &self,
        conversation: &str,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.ext_mcp.library.servers().is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let available = self.ai_available_tools(conversation);
        let open = self.ai_inspector_is(AiInspectorKind::ExternalMcp);
        let (hint, caption) = if self.ai_ext_mcp_session_disabled.contains(conversation) {
            (
                wb.ai_ext_mcp_pill_off.to_owned(),
                wb.ai_ext_mcp_pill_off.to_owned(),
            )
        } else if !self.ai_assistant_mode_for(conversation) {
            (ux.mcp_pure_chat.to_owned(), "MCP".to_owned())
        } else if available.tools > 0 {
            (
                copy::fill(
                    wb.ai_ext_mcp_pill_connected,
                    &[
                        ("servers", &available.servers.to_string()),
                        ("tools", &available.tools.to_string()),
                    ],
                ),
                format!("MCP · {}", available.tools),
            )
        } else {
            (ux.mcp_none_enabled.to_owned(), "MCP".to_owned())
        };
        let hint = if available.issues > 0 {
            format!(
                "{hint}\n{}",
                copy::fill_count(ux.mcp_issues, available.issues)
            )
        } else {
            hint
        };
        let ink = if available.issues > 0 {
            palette::WARNING
        } else if available.tools > 0 || open {
            palette::ACCENT_ON_TINT
        } else {
            palette::TEXT_SECONDARY
        };
        Some(
            div()
                .id("ai.ext_mcp.pill")
                .debug_selector(|| "ai.ext_mcp.pill".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .gap(metrics.space(spacing::HAIRLINE))
                .h(metrics.compact_control_height())
                .when(compact, |b| b.w(metrics.compact_control_height()))
                .when(!compact, |b| b.px(metrics.space(spacing::NARROW)))
                .rounded(metrics.radius_small())
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(ink))
                .cursor_pointer()
                .tab_stop(true)
                .focusable()
                .focus(|s| s.bg(theme::swatch(palette::ACCENT_TINT)))
                .when(open, |b| b.bg(theme::swatch(palette::ACCENT_TINT)))
                .hover(|s| s.bg(theme::swatch(palette::SURFACE_HOVER)))
                .tooltip(components::tooltip(hint))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.ai_open_inspector(AiInspectorKind::ExternalMcp, window, cx);
                }))
                .child(icons::icon(
                    if available.issues > 0 {
                        Icon::AlertTriangle
                    } else {
                        Icon::Plug
                    },
                    metrics.small_icon_size(),
                    theme::swatch(ink),
                ))
                .when(!compact, |row| {
                    row.child(div().whitespace_nowrap().child(caption))
                }),
        )
    }

    pub(super) fn ai_ext_mcp_panel(&self, conversation: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let active = !self.ai_ext_mcp_session_disabled.contains(conversation);
        let conv = conversation.to_owned();
        let servers = self.ext_mcp.library.servers();

        let mut panel = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .text_size(metrics.caption_size())
            .text_color(theme::swatch(palette::TEXT_SECONDARY))
            .debug_selector(|| "ai.ext_mcp.popover".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(ux.mcp_chat_scope),
                    )
                    .child(
                        inspector_switch(
                            "ai.ext_mcp.session_toggle".to_owned(),
                            active,
                            wb.ai_ext_mcp_session_toggle,
                            metrics,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.ai_ext_mcp_session_disabled.remove(&conv) {
                                this.ai_ext_mcp_session_disabled.insert(conv.clone());
                            }
                            cx.notify();
                        })),
                    ),
            )
            .when(
                active && !self.ai_assistant_mode_for(conversation),
                |panel| {
                    panel.child(
                        div()
                            .w_full()
                            .whitespace_normal()
                            .pb(metrics.space(spacing::TIGHT))
                            .child(ux.mcp_pure_chat),
                    )
                },
            );
        if servers.is_empty() {
            panel = panel.child(div().whitespace_normal().child(wb.ext_mcp_empty));
        }
        for (index, server) in servers.iter().enumerate() {
            panel = panel.child(self.ai_server_row(conversation, index, server, active, cx));
        }
        panel.child(
            components::compact_button(ux.mcp_manage, Variant::Secondary, metrics)
                .id("ai.ext_mcp.settings")
                .debug_selector(|| "ai.ext_mcp.settings".to_owned())
                .mt(metrics.space(spacing::TIGHT))
                .tab_stop(true)
                .focusable()
                .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.ai_close_inspector(window, cx);
                    this.open_ai_settings_item(super::super::settings::Item::ExternalMcp, cx);
                })),
        )
    }

    fn ai_server_row(
        &self,
        conversation: &str,
        index: usize,
        server: &ExternalMcpServerConfig,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let metrics = self.metrics();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = copy::ai_ux::ai_ux_for(locale);
        let id = server.id;
        let status = self
            .ext_mcp
            .runtime(id)
            .map_or(&ServerStatus::Disconnected, |r| &r.status);
        let muted = self.ai_server_muted(conversation, id);
        let (words, tone, reconnect, detail) = match status {
            _ if !server.enabled => (ux.mcp_disabled.to_owned(), Tone::Neutral, false, None),
            ServerStatus::Connected { tools, .. } => {
                let count = allowed_count(server, status);
                let text = match (count, tools.len()) {
                    (0, 0) => ux.mcp_no_tools.to_owned(),
                    (1, 1) => ux.mcp_one_ready.to_owned(),
                    (_, total) => copy::fill(
                        ux.mcp_tools_ready,
                        &[
                            ("active", &count.to_string()),
                            ("total", &total.to_string()),
                        ],
                    ),
                };
                (
                    text,
                    if active && !muted && count > 0 {
                        Tone::Positive
                    } else {
                        Tone::Neutral
                    },
                    false,
                    None,
                )
            }
            ServerStatus::Connecting => (
                wb.ext_mcp_status_connecting.to_owned(),
                Tone::Info,
                false,
                None,
            ),
            ServerStatus::VaultLocked => (
                wb.ext_mcp_status_vault_locked.to_owned(),
                Tone::Warning,
                true,
                Some(wb.ext_mcp_vault_locked_detail.to_owned()),
            ),
            ServerStatus::Error { message, .. } => (
                wb.ext_mcp_status_error.to_owned(),
                Tone::Danger,
                true,
                Some(message.clone()),
            ),
            _ => (
                wb.ext_mcp_status_disconnected.to_owned(),
                Tone::Neutral,
                true,
                None,
            ),
        };

        let mut header = div()
            .flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_w_0()
                    .gap(metrics.space(spacing::HALF))
                    .child(
                        div()
                            .id(SharedString::from(format!("ai.ext_mcp.name.{index}")))
                            .min_w_0()
                            .truncate()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .tooltip(components::tooltip(server.name.clone()))
                            .child(server.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HAIRLINE))
                            .child(components::status_dot(tone, metrics))
                            .child(words),
                    ),
            );
        if active && reconnect {
            header = header.child(
                components::compact_button(wb.ext_mcp_reconnect, Variant::Secondary, metrics)
                    .id(SharedString::from(format!(
                        "ai.ext_mcp.server.reconnect.{index}"
                    )))
                    .debug_selector(move || format!("ai.ext_mcp.server.reconnect.{index}"))
                    .tab_stop(true)
                    .focusable()
                    .focus(|s| s.border_color(theme::swatch(palette::FOCUS_RING)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ext_mcp_connect_server(id, true, cx);
                    })),
            );
        } else if active && server.enabled && matches!(status, ServerStatus::Connected { .. }) {
            let conv = conversation.to_owned();
            header = header.child(
                inspector_switch(
                    format!("ai.ext_mcp.server.toggle.{index}"),
                    !muted,
                    if muted {
                        wb.ai_ext_mcp_server_toggle_on
                    } else {
                        wb.ai_ext_mcp_server_toggle_off
                    },
                    metrics,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let muted = this
                        .ai_ext_mcp_muted_servers
                        .entry(conv.clone())
                        .or_default();
                    if !muted.remove(&id) {
                        muted.insert(id);
                    }
                    cx.notify();
                })),
            );
        }
        div()
            .flex()
            .flex_col()
            .debug_selector(move || format!("ai.ext_mcp.server.{index}"))
            .w_full()
            .min_w_0()
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .py(metrics.space(spacing::TIGHT))
            .gap(metrics.space(spacing::HAIRLINE))
            .child(header)
            .when_some(detail, |row, detail| {
                row.child(
                    div()
                        .w_full()
                        .whitespace_normal()
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(detail),
                )
            })
    }
}
