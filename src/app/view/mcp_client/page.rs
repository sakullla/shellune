//! External servers, their effective permissions and the focused editor.

use super::*;
use crate::app::components::{ButtonSize, ControlState};

/// Keep short fields beside one another while there is room for a usable input.
const INPUT_BASIS: f32 = 176.;
const TIMEOUT_WIDTH: f32 = 124.;
const DIAGNOSTIC_HEIGHT: f32 = 128.;
const EMPTY_DESCRIPTION_WIDTH: f32 = 430.;
const ARGUMENTS_BASIS: f32 = 258.;
const SECRETS_HEADING_BASIS: f32 = 242.;
const KEY_BASIS: f32 = 150.;

#[derive(Clone, Copy)]
enum GrantTarget<'a> {
    Draft,
    Default(ExternalMcpServerId),
    Tool(ExternalMcpServerId, &'a str),
}

fn stack(metrics: theme::Metrics) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
}

fn row(metrics: theme::Metrics) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .min_w_0()
        .gap(metrics.space(spacing::TIGHT))
}

fn section(metrics: theme::Metrics) -> Div {
    stack(metrics)
        .flex_none()
        .px(metrics.space(spacing::BASE))
        .py(metrics.space(spacing::SNUG))
        .border_t_1()
        .border_color(theme::swatch(palette::BORDER_SUBTLE))
}

fn title(text: impl Into<SharedString>, metrics: theme::Metrics) -> Div {
    div()
        .min_w_0()
        .text_size(metrics.body_size())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::swatch(palette::TEXT_PRIMARY))
        .child(text.into())
}

/// In a wrapping flex row GPUI measures a shrinkable CJK label at one
/// character. Keep short labels on one line and let their sibling wrap.
fn inline_title(text: impl Into<SharedString>, metrics: theme::Metrics) -> Div {
    title(text, metrics).flex_none().whitespace_nowrap()
}

fn caption(text: impl Into<SharedString>, metrics: theme::Metrics) -> Div {
    div()
        .min_w_0()
        .whitespace_normal()
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .child(text.into())
}

fn action(
    icon: Icon,
    text: impl Into<SharedString>,
    variant: Variant,
    metrics: theme::Metrics,
) -> Div {
    components::icon_label_button_sized(icon, text, variant, ButtonSize::Compact, metrics)
}

fn tools_count(locale: copy::Locale, count: usize) -> String {
    if count == 1 {
        return mcp_redesign_ux_for(locale).external_one_tool.to_owned();
    }
    copy::fill(
        copy::workbench_ux::workbench_ux_for(locale).ext_mcp_tools_count,
        &[("count", &count.to_string())],
    )
}

fn grant_label(locale: copy::Locale, grant: Option<ExternalMcpGrant>) -> &'static str {
    let ux = mcp_redesign_ux_for(locale);
    match grant {
        None => ux.external_inherit,
        Some(ExternalMcpGrant::Never) => ux.external_block,
        Some(ExternalMcpGrant::Ask) => ux.external_ask,
        Some(ExternalMcpGrant::Always) => ux.external_allow,
    }
}

impl ShelluneView {
    /// The list and the draft have distinct navigation states. A second Add
    /// or Edit button can never overwrite the user's active form.
    pub(in crate::app::view) fn settings_ext_mcp_clients_page(
        &self,
        cx: &mut Context<Self>,
    ) -> Div {
        self.ext_mcp.focus.borrow_mut().begin_frame();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let card = self
            .settings_surface_card("ext-mcp-clients")
            .p(px(0.))
            .gap(px(0.))
            .flex_none()
            .overflow_hidden();
        if let Some(problem) = self.ext_mcp.library.read_problem() {
            return card.p(metrics.space(spacing::BASE)).child(
                components::callout_frame(Tone::Danger, "settings.ext_mcp.read_problem", metrics)
                    .child(
                        stack(metrics)
                            .flex_1()
                            .child(title(ux.external_unreadable, metrics))
                            .child(caption(problem.to_owned(), metrics)),
                    ),
            );
        }
        if let Some(editor) = self.ext_mcp.editor.as_ref() {
            return card.child(self.settings_ext_mcp_editor(editor, cx));
        }
        let servers = self.ext_mcp.library.servers();
        let add = self
            .ext_mcp_control(
                "settings.ext_mcp.add",
                action(Icon::Plus, wb.ext_mcp_add, Variant::Primary, metrics),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.ext_mcp_open_add_editor(cx)));
        if servers.is_empty() {
            return card.child(
                stack(metrics)
                    .items_center()
                    .px(metrics.space(spacing::BASE))
                    .py(metrics.space(spacing::LOOSE + spacing::BASE))
                    .gap(metrics.space(spacing::SNUG))
                    .debug_selector(|| "settings.ext_mcp.empty".to_owned())
                    .child(icons::icon(
                        Icon::Plug,
                        metrics.control_height(),
                        theme::swatch(palette::ACCENT),
                    ))
                    .child(
                        stack(metrics)
                            .items_center()
                            .debug_selector(|| "settings.ext_mcp.header".to_owned())
                            .child(title(wb.ext_mcp_empty, metrics))
                            .child(
                                caption(ux.external_empty, metrics)
                                    .max_w(metrics.scale(EMPTY_DESCRIPTION_WIDTH))
                                    .text_center(),
                            ),
                    )
                    .child(add),
            );
        }
        let connected = servers
            .iter()
            .filter(|server| {
                server.enabled
                    && self.ext_mcp.runtime(server.id).is_some_and(|rt| {
                        matches!(rt.status, ExternalMcpServerStatus::Connected { .. })
                    })
            })
            .count();
        let summary = copy::fill(
            ux.external_summary,
            &[
                ("active", &connected.to_string()),
                ("total", &servers.len().to_string()),
            ],
        );
        card.child(
            row(metrics)
                .debug_selector(|| "settings.ext_mcp.header".to_owned())
                .justify_between()
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::SNUG))
                .child(inline_title(summary, metrics))
                .child(add),
        )
        .children(
            servers
                .iter()
                .enumerate()
                .map(|(index, server)| self.settings_ext_mcp_server_row(index, server, cx)),
        )
    }

    fn settings_ext_mcp_server_row(
        &self,
        index: usize,
        server: &ExternalMcpServerConfig,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let ux = mcp_redesign_ux_for(locale);
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let id = server.id;
        let rt = self.ext_mcp.runtime(id);
        let status = rt.map(|entry| &entry.status);
        let prefix = format!("settings.ext_mcp.server.{index}");
        let enabled = server.enabled;
        let (tone, label) = match status {
            _ if !enabled => (Tone::Neutral, ux.external_disabled),
            Some(ExternalMcpServerStatus::Connected { .. }) => {
                (Tone::Positive, wb.ext_mcp_status_connected)
            }
            Some(ExternalMcpServerStatus::Connecting) => {
                (Tone::Accent, wb.ext_mcp_status_connecting)
            }
            Some(ExternalMcpServerStatus::VaultLocked) => {
                (Tone::Warning, wb.ext_mcp_status_vault_locked)
            }
            Some(ExternalMcpServerStatus::Error { .. }) => (Tone::Danger, wb.ext_mcp_status_error),
            _ => (Tone::Neutral, wb.ext_mcp_status_disconnected),
        };
        let (icon, transport) = match server.transport {
            ExternalMcpTransport::Stdio { .. } => (Icon::Terminal, "stdio"),
            ExternalMcpTransport::StreamableHttp { .. } => (Icon::Globe, "HTTP"),
        };
        let target = transport_summary(&server.transport);
        let summary = format!("{transport} · {target}");
        let metadata = status
            .and_then(ExternalMcpServerStatus::server_info)
            .and_then(|info| info.server_name.as_deref())
            .filter(|name| !name.is_empty() && *name != server.name)
            .map_or_else(|| summary.clone(), |name| format!("{summary} · {name}"));
        let mut server_row =
            section(metrics).debug_selector(move || format!("settings.ext_mcp.server.{index}"));
        if self.ext_mcp.pending_remove == Some(id) {
            let question = copy::fill(ux.external_remove, &[("name", &server.name)]);
            return server_row
                .child(
                    title(question, metrics)
                        .whitespace_normal()
                        .debug_selector(move || {
                            format!("settings.ext_mcp.server.{index}.remove.question")
                        }),
                )
                .child(caption(summary, metrics).truncate())
                .child(
                    row(metrics)
                        .justify_between()
                        .child(
                            caption(ux.external_remove_detail, metrics)
                                .flex_grow()
                                .flex_basis(metrics.scale(INPUT_BASIS)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(metrics.space(spacing::TIGHT))
                                .child(
                                    self.ext_mcp_control(
                                        format!("{prefix}.remove.cancel"),
                                        components::compact_button(
                                            self.strings().files_cancel,
                                            Variant::Secondary,
                                            metrics,
                                        ),
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.ext_mcp.pending_remove = None;
                                            this.ext_mcp_return_to_row(id, "remove");
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    self.ext_mcp_control(
                                        format!("{prefix}.remove.confirm"),
                                        components::compact_button(
                                            wb.ext_mcp_remove,
                                            Variant::Danger,
                                            metrics,
                                        ),
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| this.ext_mcp_remove_server(id, cx),
                                    )),
                                ),
                        ),
                );
        }
        let top =
            div()
                .flex()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.space(spacing::SNUG))
                .child(
                    icons::icon(
                        icon,
                        metrics.icon_size(),
                        theme::swatch(palette::TEXT_SECONDARY),
                    )
                    .flex_none(),
                )
                .child(
                    stack(metrics)
                        .flex_1()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(
                            title(server.name.clone(), metrics)
                                .truncate()
                                .debug_selector(move || {
                                    format!("settings.ext_mcp.server.{index}.name")
                                }),
                        )
                        .child(
                            caption(summary, metrics)
                                .truncate()
                                .id(("ext-mcp-target", index))
                                .tooltip(components::tooltip(metadata)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::HALF))
                        .flex_none()
                        .child(components::status_dot(tone, metrics))
                        .child(caption(label, metrics).whitespace_nowrap().debug_selector(
                            move || format!("settings.ext_mcp.server.{index}.status"),
                        )),
                )
                .child(
                    self.ext_mcp_control(
                        format!("{prefix}.enabled"),
                        components::switch(enabled, metrics),
                        cx,
                    )
                    .tooltip(components::tooltip(if enabled {
                        wb.ext_mcp_disable
                    } else {
                        wb.ext_mcp_enable
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ext_mcp_toggle_enabled(id, !enabled, cx)
                    })),
                );
        server_row = server_row.child(top);

        let tools = status
            .map(ExternalMcpServerStatus::connected_tools)
            .unwrap_or_default();
        let expanded = rt.is_some_and(|rt| rt.tools_expanded);
        let permissions = if tools.is_empty() {
            ux.external_permissions.to_owned()
        } else {
            tools_count(locale, tools.len())
        };
        let mut actions = row(metrics)
            .gap(metrics.space(spacing::HALF))
            .child(
                self.ext_mcp_control(
                    format!("{prefix}.tools.toggle"),
                    action(
                        if expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        permissions,
                        Variant::Ghost,
                        metrics,
                    ),
                    cx,
                )
                .tooltip(components::tooltip(ux.external_permissions))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ext_mcp.runtime_mut(id).tools_expanded = !expanded;
                    cx.notify();
                })),
            )
            .child(
                caption(grant_label(locale, Some(server.default_grant)), metrics)
                    .flex_none()
                    .whitespace_nowrap(),
            )
            .child(div().flex_1());
        if enabled && !matches!(status, Some(ExternalMcpServerStatus::Connecting)) {
            let (icon, label) = match status {
                Some(ExternalMcpServerStatus::VaultLocked) => (Icon::Unlock, ux.external_unlock),
                Some(ExternalMcpServerStatus::Disconnected) => (Icon::Plug, ux.external_connect),
                _ => (Icon::Refresh, wb.ext_mcp_reconnect),
            };
            actions = actions.child(
                self.ext_mcp_control(
                    format!("{prefix}.reconnect"),
                    action(icon, label, Variant::Ghost, metrics),
                    cx,
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| this.ext_mcp_connect_server(id, true, cx)),
                ),
            );
        }
        let actions = actions
            .child(
                self.ext_mcp_control(
                    format!("{prefix}.edit"),
                    action(Icon::Pencil, wb.ext_mcp_edit, Variant::Ghost, metrics),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.ext_mcp_open_edit_editor(id, cx))),
            )
            .child(
                self.ext_mcp_control(
                    format!("{prefix}.remove"),
                    components::icon_only_button(Icon::Trash, metrics),
                    cx,
                )
                .tooltip(components::tooltip(wb.ext_mcp_remove))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ext_mcp.pending_remove = Some(id);
                    this.ext_mcp_return_to_row(id, "remove.cancel");
                    cx.notify();
                })),
            );
        server_row = server_row.child(actions);
        if let Some(ExternalMcpServerStatus::Error { message, stderr }) = status {
            let open = rt.is_some_and(|rt| rt.error_expanded);
            let mut detail = row(metrics)
                .debug_selector(|| "settings.ext_mcp.server.error".to_owned())
                .child(
                    caption(message.clone(), metrics)
                        .flex_1()
                        .text_color(Tone::Danger.text()),
                );
            if let Some(stderr) = stderr {
                detail = detail.child(
                    self.ext_mcp_control(
                        format!("{prefix}.view_error"),
                        action(
                            if open {
                                Icon::ChevronUp
                            } else {
                                Icon::ChevronDown
                            },
                            wb.ext_mcp_view_error,
                            Variant::Ghost,
                            metrics,
                        ),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.ext_mcp.runtime_mut(id).error_expanded = !open;
                        cx.notify();
                    })),
                );
                if open {
                    detail = detail.child(
                        caption(stderr.clone(), metrics)
                            .id(("settings.ext_mcp.server.stderr", index))
                            .w_full()
                            .max_h(metrics.scale(DIAGNOSTIC_HEIGHT))
                            .overflow_y_scroll()
                            .p(metrics.space(spacing::TIGHT))
                            .rounded(metrics.radius_small())
                            .bg(theme::swatch(palette::SURFACE_SUNKEN))
                            .font_family(crate::app::terminal::monospace_family()),
                    );
                }
            }
            server_row = server_row.child(detail);
        } else if matches!(status, Some(ExternalMcpServerStatus::VaultLocked)) {
            server_row = server_row.child(
                caption(wb.ext_mcp_vault_locked_detail, metrics)
                    .debug_selector(|| "settings.ext_mcp.server.vault_locked".to_owned()),
            );
        }
        if expanded {
            server_row = server_row.child(self.ext_mcp_permissions(index, server, status, cx));
        }
        server_row
    }

    fn ext_mcp_grant_select(
        &self,
        base: &str,
        selected: Option<ExternalMcpGrant>,
        target: GrantTarget<'_>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let options = matches!(target, GrantTarget::Tool(_, _))
            .then_some(None)
            .into_iter()
            .chain(ExternalMcpGrant::ALL.into_iter().map(Some));
        components::segmented(metrics).children(options.map(|grant| {
            let suffix = grant.map_or("default", ExternalMcpGrant::as_str);
            let item = self.ext_mcp_control(
                format!("{base}.{suffix}"),
                components::segment(grant_label(locale, grant), selected == grant, metrics),
                cx,
            );
            match target {
                GrantTarget::Draft => item.on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = this.ext_mcp.editor.as_mut()
                        && let Some(grant) = grant
                        && editor.default_grant != grant
                    {
                        editor.default_grant = grant;
                        editor.changed();
                        cx.notify();
                    }
                })),
                GrantTarget::Default(id) => item.on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(grant) = grant {
                        this.ext_mcp_set_server_grant(id, grant, cx);
                    }
                })),
                GrantTarget::Tool(id, name) => {
                    let name = name.to_owned();
                    item.on_click(cx.listener(move |this, _, _, cx| {
                        if selected != grant {
                            this.ext_mcp_set_tool_grant(id, name.clone(), grant, cx);
                        }
                    }))
                }
            }
        }))
    }

    fn ext_mcp_permissions(
        &self,
        index: usize,
        server: &ExternalMcpServerConfig,
        status: Option<&ExternalMcpServerStatus>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = mcp_redesign_ux_for(self.workspace.locale());
        let tools = status
            .map(ExternalMcpServerStatus::connected_tools)
            .unwrap_or_default();
        let prefix = format!("settings.ext_mcp.server.{index}");
        let mut permissions = stack(metrics)
            .debug_selector(move || format!("settings.ext_mcp.server.{index}.tools.list"))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .pt(metrics.space(spacing::TIGHT))
            .child(
                row(metrics)
                    .justify_between()
                    .child(inline_title(ux.external_default, metrics))
                    .child(self.ext_mcp_grant_select(
                        &format!("{prefix}.grant"),
                        Some(server.default_grant),
                        GrantTarget::Default(server.id),
                        cx,
                    )),
            );
        if server.default_grant == ExternalMcpGrant::Always
            || server
                .tool_overrides
                .iter()
                .any(|entry| entry.grant == ExternalMcpGrant::Always)
        {
            permissions = permissions.child(caption(ux.external_risk, metrics));
        }
        if tools.is_empty() {
            let hint = if matches!(status, Some(ExternalMcpServerStatus::Connected { .. })) {
                ux.external_no_tools
            } else {
                ux.external_unknown_tools
            };
            permissions = permissions.child(caption(hint, metrics));
        }
        // Keep override resets reachable when the server is disabled or no
        // longer reports a previously configured tool.
        let entries = tools
            .iter()
            .map(|tool| (&tool.name, tool.description.as_str()))
            .chain(
                server
                    .tool_overrides
                    .iter()
                    .filter(|entry| !tools.iter().any(|tool| tool.name == entry.tool_name))
                    .map(|entry| (&entry.tool_name, "")),
            );
        for (tool_index, (name, description)) in entries.enumerate() {
            let grant = server
                .tool_overrides
                .iter()
                .find(|entry| &entry.tool_name == name)
                .map(|entry| entry.grant);
            let tool = row(metrics)
                .justify_between()
                .pt(metrics.space(spacing::TIGHT))
                .border_t_1()
                .border_color(theme::swatch(palette::BORDER_SUBTLE))
                .child(
                    stack(metrics)
                        .flex_grow()
                        .flex_basis(metrics.scale(INPUT_BASIS))
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(
                            caption(name.clone(), metrics)
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .font_family(crate::app::terminal::monospace_family()),
                        )
                        .when(!description.is_empty(), |el| {
                            el.child(caption(description.to_owned(), metrics))
                        }),
                )
                .child(self.ext_mcp_grant_select(
                    &format!("{prefix}.tool.{tool_index}"),
                    grant,
                    GrantTarget::Tool(server.id, name),
                    cx,
                ));
            permissions = permissions.child(tool);
        }
        permissions
    }

    fn ext_mcp_labeled_input(
        &self,
        label: &'static str,
        id: &'static str,
        field: &Entity<TextField>,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        stack(metrics)
            .gap(metrics.space(spacing::HALF))
            .child(caption(label, metrics).font_weight(FontWeight::MEDIUM))
            .child(self.ext_mcp_field(id, field, cx))
    }

    fn settings_ext_mcp_editor(&self, editor: &ExternalMcpEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = mcp_redesign_ux_for(locale);
        let stdio = editor.transport_kind == ExternalMcpTransportKind::Stdio;
        let mut form = stack(metrics)
            .gap(px(0.))
            .debug_selector(|| "settings.ext_mcp.editor".to_owned());
        if editor.saving {
            return form.p(metrics.space(spacing::BASE)).child(
                row(metrics)
                    .child(components::loading_indicator(metrics))
                    .child(inline_title(ux.external_save_busy, metrics)),
            );
        }
        let header = row(metrics)
            .debug_selector(|| "settings.ext_mcp.editor.header".to_owned())
            .justify_between()
            .child(inline_title(
                if editor.id.is_some() {
                    ux.external_edit
                } else {
                    wb.ext_mcp_add
                },
                metrics,
            ))
            .child(
                self.ext_mcp_control(
                    "settings.ext_mcp.editor.enabled",
                    components::labelled_switch(
                        editor.enabled,
                        ux.external_enabled,
                        "settings.ext_mcp.editor.enabled",
                        metrics,
                    ),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(editor) = this.ext_mcp.editor.as_mut() {
                        editor.enabled = !editor.enabled;
                        editor.changed();
                        cx.notify();
                    }
                })),
            );
        let common = row(metrics)
            .items_start()
            .gap(metrics.space(spacing::SNUG))
            .child(
                self.ext_mcp_labeled_input(
                    ux.external_name,
                    "settings.ext_mcp.editor.name",
                    &editor.name,
                    cx,
                )
                .flex_grow()
                .flex_basis(metrics.scale(INPUT_BASIS)),
            )
            .child(
                self.ext_mcp_labeled_input(
                    ux.external_timeout,
                    "settings.ext_mcp.editor.timeout",
                    &editor.timeout_secs,
                    cx,
                )
                .w(metrics.scale(TIMEOUT_WIDTH))
                .max_w_full(),
            );
        let transport = components::segmented(metrics)
            .child(
                self.ext_mcp_control(
                    "settings.ext_mcp.editor.transport.stdio",
                    components::segment(ux.external_stdio, stdio, metrics),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ext_mcp_switch_transport(ExternalMcpTransportKind::Stdio, cx)
                })),
            )
            .child(
                self.ext_mcp_control(
                    "settings.ext_mcp.editor.transport.http",
                    components::segment(ux.external_http, !stdio, metrics),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ext_mcp_switch_transport(ExternalMcpTransportKind::StreamableHttp, cx)
                })),
            );
        let mut fields = stack(metrics)
            .gap(metrics.space(spacing::SNUG))
            .p(metrics.space(spacing::BASE))
            .child(header)
            .child(common)
            .child(row(metrics).child(transport));
        if stdio {
            fields = fields
                .child(
                    row(metrics)
                        .items_start()
                        .gap(metrics.space(spacing::SNUG))
                        .child(
                            self.ext_mcp_labeled_input(
                                ux.external_command,
                                "settings.ext_mcp.editor.command",
                                &editor.command,
                                cx,
                            )
                            .flex_grow()
                            .flex_basis(metrics.scale(INPUT_BASIS)),
                        )
                        .child(
                            self.ext_mcp_labeled_input(
                                ux.external_args,
                                "settings.ext_mcp.editor.args",
                                &editor.args,
                                cx,
                            )
                            .flex_grow()
                            .flex_basis(metrics.scale(ARGUMENTS_BASIS)),
                        ),
                )
                .child(caption(ux.external_stdio_hint, metrics))
                .child(self.ext_mcp_labeled_input(
                    ux.external_cwd,
                    "settings.ext_mcp.editor.cwd",
                    &editor.cwd,
                    cx,
                ));
        } else {
            fields = fields.child(self.ext_mcp_labeled_input(
                ux.external_url,
                "settings.ext_mcp.editor.url",
                &editor.url,
                cx,
            ));
            let url = editor.url.read(cx).text().trim();
            if let Some(host) = ai_requires_insecure_http_confirmation(url) {
                let confirmed = editor.confirmed_http_url.as_deref() == Some(url);
                let label = copy::fill(ux.external_plaintext, &[("host", &host)]);
                fields = fields.child(
                    self.ext_mcp_control(
                        "settings.ext_mcp.editor.allow_insecure_http",
                        div()
                            .flex()
                            .items_center()
                            .gap(metrics.space(spacing::HALF))
                            .w_full()
                            .min_w_0()
                            .cursor_pointer()
                            .child(components::checkbox_target(confirmed, metrics))
                            .child(
                                caption(label, metrics)
                                    .text_color(Tone::Warning.text())
                                    .flex_1(),
                            ),
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.ext_mcp.editor.as_mut() {
                            let current = editor.url.read(cx).text().trim();
                            editor.confirmed_http_url = (!confirmed).then(|| current.to_owned());
                            editor.changed();
                            cx.notify();
                        }
                    })),
                );
            }
        }
        form = form
            .child(fields)
            .child(self.ext_mcp_secret_fields(editor, cx));
        let mut policy = section(metrics).child(
            row(metrics)
                .justify_between()
                .child(inline_title(ux.external_default, metrics))
                .child(self.ext_mcp_grant_select(
                    "settings.ext_mcp.editor.grant",
                    Some(editor.default_grant),
                    GrantTarget::Draft,
                    cx,
                )),
        );
        if editor.default_grant == ExternalMcpGrant::Always {
            policy = policy.child(caption(ux.external_risk, metrics));
        }
        form.child(policy)
            .child(self.ext_mcp_editor_actions(editor, cx))
    }

    fn ext_mcp_secret_fields(&self, editor: &ExternalMcpEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let ux = mcp_redesign_ux_for(self.workspace.locale());
        let stdio = editor.transport_kind == ExternalMcpTransportKind::Stdio;
        let mut fields = section(metrics).child(
            row(metrics)
                .debug_selector(|| "settings.ext_mcp.editor.secrets_header".to_owned())
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .min_w_0()
                        .flex_grow()
                        .flex_basis(metrics.scale(SECRETS_HEADING_BASIS))
                        .gap(metrics.space(spacing::TIGHT))
                        .child(icons::icon(
                            Icon::Lock,
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_SECONDARY),
                        ))
                        .child(inline_title(
                            if stdio {
                                ux.external_env
                            } else {
                                ux.external_headers
                            },
                            metrics,
                        ))
                        .child(
                            caption(ux.external_secret_hint, metrics)
                                .flex_grow()
                                .flex_basis(metrics.scale(INPUT_BASIS))
                                .debug_selector(|| "settings.ext_mcp.vault_hint".to_owned()),
                        ),
                )
                .child(
                    self.ext_mcp_control(
                        "settings.ext_mcp.editor.add_secret",
                        action(Icon::Plus, ux.external_add_secret, Variant::Ghost, metrics),
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.ext_mcp_add_secret_row(cx))),
                ),
        );
        if !editor.other_secret_rows.is_empty() {
            fields = fields.child(
                caption(ux.external_secret_replace, metrics).text_color(Tone::Warning.text()),
            );
        }
        for (index, secret) in editor.secret_rows.iter().enumerate() {
            let prefix = format!("settings.ext_mcp.editor.secret.{index}");
            fields = fields.child(
                div()
                    .flex()
                    .items_start()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(move || format!("settings.ext_mcp.editor.secret.{index}"))
                    .child(
                        row(metrics)
                            .flex_1()
                            .items_start()
                            .child(
                                self.ext_mcp_field(format!("{prefix}.key"), &secret.key, cx)
                                    .flex_grow()
                                    .flex_basis(metrics.scale(KEY_BASIS)),
                            )
                            .child(
                                self.ext_mcp_field(format!("{prefix}.value"), &secret.value, cx)
                                    .flex_grow()
                                    .flex_basis(metrics.scale(INPUT_BASIS)),
                            ),
                    )
                    .child(
                        self.ext_mcp_control(
                            format!("{prefix}.remove"),
                            components::icon_only_button(Icon::Close, metrics),
                            cx,
                        )
                        .tooltip(components::tooltip(ux.external_remove_secret))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ext_mcp_remove_secret_row(index, cx)
                        })),
                    ),
            );
        }
        fields
    }

    fn ext_mcp_editor_actions(&self, editor: &ExternalMcpEditor, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let wb = copy::workbench_ux::workbench_ux_for(locale);
        let ux = mcp_redesign_ux_for(locale);
        let mut footer = section(metrics);
        if editor.confirm_discard {
            return footer.child(
                row(metrics)
                    .justify_between()
                    .child(inline_title(ux.external_discard_question, metrics))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(metrics.space(spacing::TIGHT))
                            .child(
                                self.ext_mcp_control(
                                    "settings.ext_mcp.editor.keep",
                                    components::compact_button(
                                        ux.external_keep_editing,
                                        Variant::Secondary,
                                        metrics,
                                    ),
                                    cx,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.ext_mcp_cancel_editor(cx)),
                                ),
                            )
                            .child(
                                self.ext_mcp_control(
                                    "settings.ext_mcp.editor.discard",
                                    components::compact_button(
                                        ux.external_discard,
                                        Variant::Danger,
                                        metrics,
                                    ),
                                    cx,
                                )
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.ext_mcp_close_editor(cx)),
                                ),
                            ),
                    ),
            );
        }
        let running = matches!(
            editor.test_status,
            Some(ExternalMcpTestStatus::Running { .. })
        );
        let feedback = match &editor.test_status {
            Some(ExternalMcpTestStatus::Succeeded { tool_count }) => Some((
                Tone::Positive,
                format!(
                    "{} · {}",
                    ux.external_test_ok,
                    tools_count(locale, *tool_count)
                ),
            )),
            Some(ExternalMcpTestStatus::Failed { message }) => Some((
                Tone::Danger,
                format!("{} · {message}", ux.external_test_failed),
            )),
            Some(ExternalMcpTestStatus::VaultLocked) => {
                Some((Tone::Warning, ux.external_vault_locked.to_owned()))
            }
            _ => None,
        };
        if let Some((tone, text)) = feedback {
            footer = footer.child(
                row(metrics)
                    .debug_selector(|| "settings.ext_mcp.editor.test_status".to_owned())
                    .child(icons::icon(
                        components::tone_icon(tone),
                        metrics.small_icon_size(),
                        tone.text(),
                    ))
                    .child(caption(text, metrics).flex_1().text_color(tone.text())),
            );
        }
        if let Some(problem) = editor.problem.as_ref() {
            footer = footer.child(
                caption(problem.clone(), metrics)
                    .text_color(Tone::Danger.text())
                    .debug_selector(|| "settings.ext_mcp.editor.problem".to_owned()),
            );
        }
        let mut actions = row(metrics);
        if running {
            actions = actions.child(
                components::compact_button_with_state(
                    ux.external_test_busy,
                    Variant::Secondary,
                    ControlState::Loading,
                    metrics,
                )
                .debug_selector(|| "settings.ext_mcp.editor.test_status".to_owned()),
            );
        } else {
            actions = actions.child(
                self.ext_mcp_control(
                    "settings.ext_mcp.editor.test",
                    action(Icon::Plug, wb.ext_mcp_test, Variant::Secondary, metrics),
                    cx,
                )
                .on_click(cx.listener(|this, event, _, cx| {
                    this.ext_mcp_test_editor(matches!(event, gpui::ClickEvent::Keyboard(_)), cx);
                })),
            );
        }
        footer.child(
            actions.child(div().flex_1()).child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .child(
                        self.ext_mcp_control(
                            "settings.ext_mcp.editor.cancel",
                            components::compact_button(
                                self.strings().files_cancel,
                                Variant::Ghost,
                                metrics,
                            ),
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.ext_mcp_cancel_editor(cx))),
                    )
                    .child(
                        self.ext_mcp_control(
                            "settings.ext_mcp.editor.save",
                            components::compact_button(ux.external_save, Variant::Primary, metrics),
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.ext_mcp_save_editor(cx))),
                    ),
            ),
        )
    }
}
