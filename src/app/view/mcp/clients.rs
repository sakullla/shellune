//! Live MCP clients share an activity-ordered list in settings and the status
//! popover. Keep action targets independent of their changing row positions.

use super::*;
use crate::app::mcp::{McpClientAction, McpClientKey};
use std::hash::{DefaultHasher, Hash, Hasher};

// GPUI retains the mouse-down state under the element ID. A new client or
// membership change must not inherit an in-progress click from an older row.
// Keep raw session IDs out of the element tree and debug selectors.
fn action_id(surface: &'static str, action: &McpClientAction) -> gpui::ElementId {
    let mut hash = DefaultHasher::new();
    action.hash(&mut hash);
    gpui::ElementId::NamedInteger(surface.into(), hash.finish())
}

pub(super) struct Group {
    key: McpClientKey,
    members: Vec<(usize, ActiveMcpSession)>,
}

impl Group {
    pub(super) fn label(&self) -> String {
        self.members[0].1.display_label()
    }

    pub(super) fn len(&self) -> usize {
        self.members.len()
    }

    fn expanded(&self, view: &ShelluneView) -> bool {
        self.len() > 1 && view.mcp.clients_expanded.contains(&self.key)
    }

    fn revoke(&self) -> McpClientAction {
        let mut ids: Vec<_> = self
            .members
            .iter()
            .map(|(_, s)| s.session_id.clone())
            .collect();
        ids.sort_unstable();
        McpClientAction::Revoke(ids)
    }
}

/// Preserve the most recent session's position and the per-session row indices.
pub(super) fn groups(sessions: Vec<ActiveMcpSession>) -> Vec<Group> {
    let mut groups = Vec::<Group>::new();
    for (idx, session) in sessions.into_iter().enumerate() {
        let key = (session.client_name.clone(), session.client_version.clone());
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => group.members.push((idx, session)),
            None => groups.push(Group {
                key,
                members: vec![(idx, session)],
            }),
        }
    }
    groups
}

impl ShelluneView {
    fn mcp_client_actions(&self) -> Vec<McpClientAction> {
        let mut actions = Vec::new();
        for group in groups(self.mcp.active_sessions()) {
            if group.len() > 1 {
                actions.push(McpClientAction::Toggle(group.key.clone()));
            }
            actions.push(group.revoke());
            if group.expanded(self) {
                actions.extend(
                    group
                        .members
                        .into_iter()
                        .map(|(_, session)| McpClientAction::Revoke(vec![session.session_id])),
                );
            }
        }
        actions
    }

    pub(super) fn mcp_client_target_visible(&self) -> bool {
        self.mcp
            .client_action
            .as_ref()
            .is_some_and(|action| self.mcp_client_actions().contains(action))
    }

    pub(super) fn mcp_step_client(
        &mut self,
        entering: bool,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let actions = self.mcp_client_actions();
        let next = if entering {
            if back {
                actions.last()
            } else {
                actions.first()
            }
        } else {
            let current = self.mcp.client_action.as_ref();
            actions
                .iter()
                .position(|action| Some(action) == current)
                .and_then(|index| {
                    if back {
                        index.checked_sub(1)
                    } else {
                        Some(index + 1)
                    }
                })
                .and_then(|index| actions.get(index))
        };
        self.mcp.client_action = next.cloned();
        if next.is_none() {
            return false;
        }
        self.mcp_focus_setting(McpStop::Clients, window, cx);
        true
    }

    fn mcp_press_client_action(
        &mut self,
        action: &McpClientAction,
        key: &McpClientKey,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        match action {
            McpClientAction::Toggle(group) => {
                if !self.mcp.clients_expanded.remove(group) {
                    self.mcp.clients_expanded.insert(group.clone());
                }
                cx.notify();
            }
            McpClientAction::Revoke(ids) if ids.len() == 1 => {
                self.mcp_revoke_client_session(ids[0].clone(), label.to_owned(), cx);
            }
            McpClientAction::Revoke(ids) => {
                let revoked = ids.iter().filter(|id| self.mcp.revoke_session(id)).count();
                if revoked == 0 {
                    return;
                }
                self.mcp.clients_expanded.remove(key);
                let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(self.workspace.locale());
                self.toast(
                    Tone::Neutral,
                    copy::fill(
                        ux.toast_clients_revoked,
                        &[("client", label), ("count", &revoked.to_string())],
                    ),
                    None,
                    cx,
                );
                self.broadcast_hub(HubBroadcast::McpUpdated, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn mcp_popover_revoke(
        &self,
        control: Div,
        group: &Group,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = group.key.clone();
        let label = group.label();
        let action = group.revoke();
        control
            .id(action_id("mcp.popover.client", &action))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.mcp_press_client_action(&action, &key, &label, cx);
            }))
    }

    fn mcp_client_control(
        &self,
        control: Stateful<Div>,
        group: &Group,
        action: McpClientAction,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = group.key.clone();
        let label = group.label();
        if self.mcp.client_action.as_ref() == Some(&action) {
            return self.mcp_control(
                McpStop::Clients,
                control,
                move |view, by_key, _, cx| {
                    if !by_key
                        || (view.mcp.client_action.as_ref() == Some(&action)
                            && view.mcp_client_target_visible())
                    {
                        view.mcp_press_client_action(&action, &key, &label, cx);
                    }
                },
                cx,
            );
        }
        control.on_click(cx.listener(move |view, _, _, cx| {
            view.mcp_press_client_action(&action, &key, &label, cx);
        }))
    }

    fn mcp_revoke_button(
        &self,
        group: &Group,
        index: usize,
        session: Option<&ActiveMcpSession>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.workspace.locale();
        let (label, id, action) = match session {
            Some(session) => (
                copy::mcp_for(locale).clients_revoke,
                format!("settings.mcp.clients.revoke.{index}"),
                McpClientAction::Revoke(vec![session.session_id.clone()]),
            ),
            None => (
                copy::mcp_redesign_ux::mcp_redesign_ux_for(locale).clients_revoke_all,
                format!("settings.mcp.clients.group.{index}.revoke_all"),
                group.revoke(),
            ),
        };
        let button = components::compact_button(label, Variant::Ghost, self.metrics())
            .id(action_id("settings.mcp.client", &action))
            .debug_selector(move || id.clone())
            .flex_none()
            .tooltip(components::tooltip(copy::mcp_for(locale).clients_hint));
        self.mcp_client_control(button, group, action, cx)
    }

    fn mcp_client_head(
        &self,
        group: &Group,
        index: usize,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let ux = copy::mcp_redesign_ux::mcp_redesign_ux_for(locale);
        let metrics = self.metrics();
        let (first_index, first) = &group.members[0];
        let active = copy::fill(
            strings.clients_last_active,
            &[(
                "when",
                &copy::relative_time(first.last_active_unix, now, locale),
            )],
        );
        let mut head = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .px(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .when(index > 0, |row| {
                row.border_t_1()
                    .border_color(theme::swatch(palette::BORDER_SUBTLE))
            })
            .debug_selector(move || format!("settings.mcp.clients.group.{index}"));
        let expanded = group.expanded(self);
        let size = group.len();
        head = if size > 1 {
            let action = McpClientAction::Toggle(group.key.clone());
            let toggle = components::icon_only_button(
                if expanded {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                metrics,
            )
            .id(action_id("settings.mcp.client", &action))
            .debug_selector(move || format!("settings.mcp.clients.group.{index}.toggle"))
            .flex_none()
            .tooltip(components::tooltip(if expanded {
                ux.clients_collapse_tip
            } else {
                ux.clients_expand_tip
            }));
            head.child(self.mcp_client_control(toggle, group, action, cx))
        } else {
            head.child(
                div()
                    .flex_none()
                    .w(metrics.hit_target())
                    .flex()
                    .justify_center()
                    .child(components::status_dot(Tone::Positive, metrics)),
            )
        };
        head.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .debug_selector(move || format!("settings.mcp.clients.group.{index}.label"))
                .id(("mcp-client-label", index))
                .tooltip(components::tooltip(group.label()))
                .child(group.label()),
        )
        .when(size > 1, |row| {
            row.child(
                components::settings_pill_badge(format!("×{size}"), Tone::Neutral, metrics)
                    .flex_none()
                    .debug_selector(move || format!("settings.mcp.clients.group.{index}.count")),
            )
        })
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(first.protocol_version.clone()),
        )
        .child(
            div()
                .flex_shrink()
                .min_w_0()
                .truncate()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(active),
        )
        .child(if size > 1 {
            self.mcp_revoke_button(group, index, None, cx)
        } else {
            self.mcp_revoke_button(group, *first_index, Some(first), cx)
        })
    }

    fn mcp_client_session(
        &self,
        group: &Group,
        index: usize,
        session: &ActiveMcpSession,
        now: u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.workspace.locale();
        let strings = copy::mcp_for(locale);
        let metrics = self.metrics();
        let connected = copy::fill(
            strings.clients_connected_at,
            &[(
                "when",
                &copy::relative_time(session.created_unix, now, locale),
            )],
        );
        let active = copy::fill(
            strings.clients_last_active,
            &[(
                "when",
                &copy::relative_time(session.last_active_unix, now, locale),
            )],
        );
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .pl(metrics.hit_target() + metrics.space(spacing::SNUG))
            .pr(metrics.space(spacing::TIGHT))
            .py(metrics.space(spacing::HALF))
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(move || format!("settings.mcp.clients.row.{index}"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(format!("{connected} · {active}")),
            )
            .child(self.mcp_revoke_button(group, index, Some(session), cx))
    }

    pub(super) fn mcp_clients_section(&self, cx: &mut Context<Self>) -> Div {
        let strings = copy::mcp_for(self.workspace.locale());
        let metrics = self.metrics();
        let sessions = self.mcp.active_sessions();
        let count = sessions.len();
        let mut header = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .text_size(metrics.caption_size())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(strings.clients_label),
            );
        let part = Self::mcp_page_part("settings.mcp.clients", metrics);
        if count == 0 {
            return part.child(
                header.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "settings.mcp.clients.empty".to_owned())
                        .child(strings.clients_empty),
                ),
            );
        }
        header = header
            .child(components::settings_pill_badge(
                count.to_string(),
                Tone::Positive,
                metrics,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .id("settings.mcp.clients.hint")
                    .child(strings.clients_hint),
            );
        let reveal = self.mcp.reveal_settings_stop.get() == Some(McpStop::Clients);
        let mut list = div()
            .id("settings.mcp.clients.list")
            .debug_selector(|| "settings.mcp.clients.list".to_owned())
            .track_scroll(&self.mcp.clients_scroll)
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .max_h(metrics.scale(MCP_CLIENTS_MAX_HEIGHT))
            .pr(crate::app::scrollbar::track_width(metrics))
            .overflow_y_scroll()
            .rounded(px(radius::MEDIUM))
            .border_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE));
        let now = crate::app::remote::now_unix();
        for (index, group) in groups(sessions).into_iter().enumerate() {
            list = list.child(self.mcp_client_head(&group, index, now, cx));
            if group.expanded(self) {
                for (index, session) in &group.members {
                    list = list.child(self.mcp_client_session(&group, *index, session, now, cx));
                }
            }
        }
        part.child(header).child(
            div()
                .relative()
                .w_full()
                .min_w_0()
                .child(list)
                .when(reveal, |el| {
                    el.child(self.mcp_scroll_target(self.settings_scroll.clone(), None))
                })
                .child(crate::app::scrollbar::bar(
                    "settings.mcp.clients.scroll",
                    self.mcp.clients_scroll.clone(),
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_display_labels_cannot_revoke_unrelated_clients() {
        let session = |id: &str, name: &str, version: Option<&str>| ActiveMcpSession {
            session_id: id.to_owned(),
            client_name: name.to_owned(),
            client_version: version.map(str::to_owned),
            protocol_version: "2025-06-18".to_owned(),
            initialized: true,
            created_unix: 0,
            last_active_unix: 0,
        };
        let sessions = vec![
            session("a", "Docs", Some("1")),
            session("b", "Docs 1", None),
            session("c", "Docs", Some("1")),
        ];
        let clients = groups(sessions.clone());
        assert_eq!(clients.len(), 2);
        assert_eq!(clients[0].label(), clients[1].label());
        assert!(clients[0].revoke() == McpClientAction::Revoke(vec!["a".into(), "c".into()]));
        let reordered = groups(sessions.into_iter().rev().collect());
        assert!(clients[0].revoke() == reordered[0].revoke());
    }
}
