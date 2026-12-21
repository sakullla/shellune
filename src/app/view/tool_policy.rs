//! AI action permissions (R4): the tool policy both the built-in assistant and the
//! local MCP server consult before a tool call, its settings page, and the
//! "always allow this capability" shortcut of the approval card and banner.
//!
//! The policy lives in `preferences.json` (`tool_policy`, absent = the default that
//! reproduces the behaviour from before policies existed). Every change is saved
//! and handed to the running MCP server at once through its shared handle.

use gpui::prelude::*;
use gpui::{Context, Div, Entity, SharedString, div};
use shellune_core::tool_policy::{
    Capability, DenyReason, Grant, PolicyDecision, ToolPolicy, is_valid_allow_entry,
};

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy::{self, Locale, tool_policy_ux::ToolPolicyStrings};
use crate::app::icons::Icon;
use crate::app::text_field::TextField;
use crate::app::theme::{self, Tone, palette, radius, spacing};

const ALLOW_PRESETS: &[&str] = &["git status", "git diff", "ls", "pwd", "uptime", "df -h"];
const DENY_PRESETS: &[&str] = &["rm -rf", "shutdown", "reboot", "mkfs", "dd"];

/// The two command lists of the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PolicyList {
    /// Commands that run without asking.
    Allow,
    /// Commands that are always refused.
    Deny,
}

impl PolicyList {
    fn id(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// The settings page's entry and command-tester fields, created once so typing keeps its caret.
pub(super) struct ToolPolicyFields {
    pub(super) allow: Entity<TextField>,
    pub(super) deny: Entity<TextField>,
    pub(super) tester: Entity<TextField>,
    pub(super) allow_feedback: Option<(Tone, String)>,
    pub(super) deny_feedback: Option<(Tone, String)>,
}

impl ToolPolicyFields {
    pub(super) fn new(locale: Locale, cx: &mut Context<ShelluneView>) -> Self {
        let strings = copy::tool_policy_ux::tool_policy_for(locale);
        let tester = cx.new(|cx| TextField::new(strings.tester_placeholder, cx));
        cx.observe(&tester, |_, _, cx| cx.notify()).detach();
        Self {
            allow: cx.new(|cx| TextField::new(strings.allow_placeholder, cx)),
            deny: cx.new(|cx| TextField::new(strings.deny_placeholder, cx)),
            tester,
            allow_feedback: None,
            deny_feedback: None,
        }
    }

    fn field(&self, list: PolicyList) -> &Entity<TextField> {
        match list {
            PolicyList::Allow => &self.allow,
            PolicyList::Deny => &self.deny,
        }
    }

    fn feedback(&self, list: PolicyList) -> Option<&(Tone, String)> {
        match list {
            PolicyList::Allow => self.allow_feedback.as_ref(),
            PolicyList::Deny => self.deny_feedback.as_ref(),
        }
    }

    fn set_feedback(&mut self, list: PolicyList, feedback: Option<(Tone, String)>) {
        match list {
            PolicyList::Allow => self.allow_feedback = feedback,
            PolicyList::Deny => self.deny_feedback = feedback,
        }
    }
}

/// The name of a capability in one language.
pub(super) fn capability_label(
    strings: &ToolPolicyStrings,
    capability: Capability,
) -> &'static str {
    match capability {
        Capability::ReadTerminal => strings.capability_read_terminal,
        Capability::ExecuteCommand => strings.capability_execute_command,
        Capability::TypeText => strings.capability_type_text,
        Capability::WriteNotes => strings.capability_write_notes,
        Capability::SftpWrite => strings.capability_sftp_write,
        Capability::ConnectHost => strings.capability_connect_host,
    }
}

fn capability_description(strings: &ToolPolicyStrings, capability: Capability) -> &'static str {
    match capability {
        Capability::ReadTerminal => strings.desc_read_terminal,
        Capability::ExecuteCommand => strings.desc_execute_command,
        Capability::TypeText => strings.desc_type_text,
        Capability::WriteNotes => strings.desc_write_notes,
        Capability::SftpWrite => strings.desc_sftp_write,
        Capability::ConnectHost => strings.desc_connect_host,
    }
}

/// The selector of a capability's grant control.
fn grant_control_id(capability: Capability) -> &'static str {
    match capability {
        Capability::ReadTerminal => "settings.tool_policy.read_terminal",
        Capability::ExecuteCommand => "settings.tool_policy.execute_command",
        Capability::TypeText => "settings.tool_policy.type_text",
        Capability::WriteNotes => "settings.tool_policy.write_notes",
        Capability::SftpWrite => "settings.tool_policy.sftp_write",
        Capability::ConnectHost => "settings.tool_policy.connect_host",
    }
}

/// The selector of the page's first control, the target of a settings search.
pub(super) const TOOL_POLICY_FIRST_CONTROL: &str = "settings.tool_policy.read_terminal";

/// Normalizes one typed list entry: words separated by single spaces, or nothing.
fn normalize_entry(raw: &str) -> Option<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

impl ShelluneView {
    /// Open this exact section without discarding a pending review.
    pub(super) fn open_tool_permissions(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let item = super::settings::Item::ToolPermissions;
        let category = item.category();
        if let Some(index) = category
            .items()
            .iter()
            .position(|candidate| *candidate == item)
        {
            self.select(crate::app::nav::Destination::Settings, window, cx);
            self.settings_select_item(category, index, cx);
        }
    }

    /// The tool policy in force (R4).
    pub(super) fn tool_policy(&self) -> ToolPolicy {
        self.linkage.tool_policy.clone().unwrap_or_default()
    }

    /// Replaces the tool policy, saves it and hands it to the running MCP server.
    ///
    /// The default policy is stored as nothing, so a file that never had one stays
    /// without it after a change is taken back.
    pub(super) fn set_tool_policy(&mut self, policy: ToolPolicy, cx: &mut Context<Self>) {
        if self.tool_policy() == policy {
            return;
        }
        self.linkage.tool_policy = (!policy.is_default()).then_some(policy);
        self.persist_preferences();
        self.sync_mcp_tool_policy();
        cx.notify();
    }

    /// Gives the running MCP server the policy in force; the next tool call uses it.
    pub(super) fn sync_mcp_tool_policy(&self) {
        let policy = self.tool_policy();
        let shared = self.mcp.shared.borrow();
        if let Some(handle) = shared.handle.as_ref()
            && handle.tool_policy().snapshot() != policy
        {
            handle.set_tool_policy(policy);
        }
    }

    /// Sets one capability's grant (R4).
    pub(super) fn set_tool_grant(
        &mut self,
        capability: Capability,
        grant: Grant,
        cx: &mut Context<Self>,
    ) {
        let mut policy = self.tool_policy();
        policy.set_grant(capability, grant);
        self.set_tool_policy(policy, cx);
    }

    /// The approval shortcut: sets `capability` to always and says where to take it
    /// back (R4).
    pub(super) fn always_allow_capability(
        &mut self,
        capability: Capability,
        cx: &mut Context<Self>,
    ) {
        self.set_tool_grant(capability, Grant::Always, cx);
        let strings = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let text = copy::fill(
            strings.toast_always_allowed,
            &[("capability", capability_label(strings, capability))],
        );
        self.toast(Tone::Positive, text, None, cx);
    }

    /// Adds a typed entry to one of the command lists. Returns whether it was added,
    /// so the field empties itself only then.
    pub(super) fn add_tool_policy_entry(
        &mut self,
        list: PolicyList,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let strings = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let Some(entry) = normalize_entry(raw) else {
            self.tool_policy_fields.set_feedback(list, None);
            cx.notify();
            return false;
        };
        if list == PolicyList::Allow && !is_valid_allow_entry(&entry) {
            self.tool_policy_fields.set_feedback(
                list,
                Some((Tone::Danger, strings.allow_invalid_entry.to_owned())),
            );
            cx.notify();
            return false;
        }
        let mut policy = self.tool_policy();
        let entries = match list {
            PolicyList::Allow => &mut policy.allow,
            PolicyList::Deny => &mut policy.deny,
        };
        if entries.contains(&entry) {
            self.tool_policy_fields.set_feedback(
                list,
                Some((Tone::Info, strings.list_duplicate_entry.to_owned())),
            );
            cx.notify();
            return true;
        }
        entries.push(entry.clone());
        let warning = if list == PolicyList::Allow {
            let high_risk = shellune_mcp::assess_approval_risk(
                &shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
                    session_id: String::new(),
                    session_label: String::new(),
                    command: entry.clone(),
                },
            )
            .is_high();
            if policy.matches_deny_list(&entry).is_some() {
                Some((
                    Tone::Warning,
                    copy::fill(strings.allow_shadowed_by_deny, &[("entry", &entry)]),
                ))
            } else if high_risk {
                Some((
                    Tone::Warning,
                    copy::fill(strings.allow_high_risk_note, &[("entry", &entry)]),
                ))
            } else {
                None
            }
        } else {
            None
        };
        self.tool_policy_fields.set_feedback(list, warning);
        self.set_tool_policy(policy, cx);
        true
    }

    /// Removes the entry at `index` from one of the command lists.
    pub(super) fn remove_tool_policy_entry(
        &mut self,
        list: PolicyList,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut policy = self.tool_policy();
        let entries = match list {
            PolicyList::Allow => &mut policy.allow,
            PolicyList::Deny => &mut policy.deny,
        };
        if index < entries.len() {
            entries.remove(index);
            self.tool_policy_fields.set_feedback(list, None);
            self.set_tool_policy(policy, cx);
        }
    }

    /// Lets Enter in either list field add what was typed.
    pub(super) fn bind_tool_policy_fields(&mut self, cx: &mut Context<Self>) {
        for list in [PolicyList::Allow, PolicyList::Deny] {
            let view = cx.entity().downgrade();
            self.tool_policy_fields
                .field(list)
                .update(cx, |field, _cx| {
                    field.on_submit(move |text, _window, app| {
                        view.update(app, |view, cx| view.add_tool_policy_entry(list, &text, cx))
                            .unwrap_or(false)
                    });
                });
        }
    }

    /// Adds what the field of `list` holds and empties it.
    fn submit_tool_policy_field(&mut self, list: PolicyList, cx: &mut Context<Self>) {
        let field = self.tool_policy_fields.field(list).clone();
        let text = field.read(cx).text().to_owned();
        if self.add_tool_policy_entry(list, &text, cx) {
            field.update(cx, |field, cx| field.set_text("", cx));
        }
    }

    /// Whether any tool-policy text field has keyboard focus.
    pub(super) fn tool_policy_field_focused(&self, window: &gpui::Window, cx: &gpui::App) -> bool {
        [
            &self.tool_policy_fields.allow,
            &self.tool_policy_fields.deny,
            &self.tool_policy_fields.tester,
        ]
        .iter()
        .any(|field| field.read(cx).focus_handle().is_focused(window))
    }

    /// The "AI action permissions" settings page (R4): one three-way control per
    /// capability, the allow and deny lists, and a way back to the defaults.
    pub(super) fn settings_tool_permissions_page(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let policy = self.tool_policy();

        let mut grants = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .debug_selector(|| "settings.tool_policy.grants".to_owned());
        for (index, capability) in Capability::ALL.into_iter().enumerate() {
            let current = policy.grant(capability);
            let options = Grant::ALL
                .iter()
                .map(|grant| {
                    let label = match grant {
                        Grant::Never => strings.grant_never,
                        Grant::Ask => strings.grant_ask,
                        Grant::Always => strings.grant_always,
                    };
                    (label.to_owned(), *grant == current)
                })
                .collect();
            let control = self.segments(
                grant_control_id(capability),
                options,
                cx,
                move |view, picked, cx| {
                    if let Some(grant) = Grant::ALL.get(picked) {
                        view.set_tool_grant(capability, *grant, cx);
                    }
                },
            );
            let row = self
                .settings_row(
                    capability.as_str(),
                    capability_label(strings, capability),
                    capability_description(strings, capability),
                    control,
                )
                .when(index > 0, |row| {
                    row.border_t_1()
                        .border_color(theme::swatch(palette::BORDER))
                });
            grants = grants.child(row);
            if capability == Capability::ReadTerminal && current == Grant::Ask {
                grants = grants.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .px(metrics.scale(spacing::BASE))
                        .pb(metrics.scale(spacing::SNUG))
                        .child(
                            components::callout_frame(
                                Tone::Info,
                                "settings.tool_policy.read_ask_note",
                                metrics,
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(strings.read_ask_note),
                            ),
                        ),
                );
            }
        }

        let grants_card = self
            .settings_surface_card("tool-policy")
            .p(gpui::px(0.0))
            .gap(gpui::px(0.0))
            .overflow_hidden()
            .child(grants);

        let reset = (!policy.is_default()).then(|| {
            div().flex().w_full().min_w_0().justify_end().child(
                components::compact_button(strings.reset_defaults, Variant::Ghost, metrics)
                    .id("settings.tool_policy.reset")
                    .debug_selector(|| "settings.tool_policy.reset".to_owned())
                    .on_click(cx.listener(|view, _event, _window, cx| {
                        view.set_tool_policy(ToolPolicy::default(), cx);
                    })),
            )
        });

        let mcp_running = self.mcp_running();
        let mcp_link = self
            .settings_surface_card("tool-policy-mcp-link")
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "settings.tool_policy.mcp_link".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.mcp_link_title),
                    )
                    .child(components::settings_pill_badge(
                        if mcp_running {
                            strings.mcp_status_running
                        } else {
                            strings.mcp_status_stopped
                        },
                        if mcp_running {
                            Tone::Positive
                        } else {
                            Tone::Neutral
                        },
                        metrics,
                    )),
            )
            .child(
                components::compact_button(strings.open_mcp_settings, Variant::Secondary, metrics)
                    .id("settings.tool_policy.open_mcp")
                    .debug_selector(|| "settings.tool_policy.open_mcp".to_owned())
                    .on_click(cx.listener(|view, _event, window, cx| {
                        view.open_mcp_settings(window, cx);
                    })),
            );

        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::SNUG))
            .debug_selector(|| "settings.tool_policy".to_owned())
            .child(mcp_link)
            .child(grants_card)
            .child(self.tool_policy_list_card(PolicyList::Allow, &policy.allow, cx))
            .child(self.tool_policy_list_card(PolicyList::Deny, &policy.deny, cx))
            .child(self.tool_policy_tester_card(&policy, cx))
            .children(reset)
    }

    /// Live dry-run command evaluator against the current policy and high-risk scanner.
    fn tool_policy_tester_card(&self, policy: &ToolPolicy, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let sample = self
            .tool_policy_fields
            .tester
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let verdict = (!sample.is_empty()).then(|| {
            let risk = shellune_mcp::assess_approval_risk(
                &shellune_mcp::ApprovalOperation::ExecuteTerminalCommand {
                    session_id: String::new(),
                    session_label: String::new(),
                    command: sample.clone(),
                },
            );
            let decision = policy.decide("execute_terminal_command", Some(&sample), risk.is_high());
            match decision {
                PolicyDecision::Run => (Tone::Positive, strings.tester_result_run.to_owned()),
                PolicyDecision::Ask if risk.is_high() => (
                    Tone::Warning,
                    strings.tester_result_ask_high_risk.to_owned(),
                ),
                PolicyDecision::Ask => (Tone::Info, strings.tester_result_ask.to_owned()),
                PolicyDecision::Deny(DenyReason::DenyList { pattern }) => (
                    Tone::Danger,
                    copy::fill(strings.tester_result_deny_list, &[("pattern", &pattern)]),
                ),
                PolicyDecision::Deny(DenyReason::CapabilityNever(_)) => (
                    Tone::Danger,
                    strings.tester_result_deny_capability.to_owned(),
                ),
            }
        });

        self.settings_surface_card("tool-policy-tester")
            .debug_selector(|| "settings.tool_policy.tester".to_owned())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.tester_title),
                    )
                    .child(self.settings_hint_line(
                        "settings.tool_policy.tester.hint".to_owned(),
                        strings.tester_hint,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .debug_selector(|| "settings.tool_policy.tester.input".to_owned())
                    .child(self.tool_policy_fields.tester.clone()),
            )
            .when_some(verdict, |card, (tone, text)| {
                card.child(
                    components::chip(text, tone, metrics)
                        .debug_selector(|| "settings.tool_policy.tester.result".to_owned()),
                )
            })
    }

    /// One command list: its title and sentence, an entry per row with a remove
    /// button, and the field that adds one.
    fn tool_policy_list_card(
        &self,
        list: PolicyList,
        entries: &[String],
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let strings = copy::tool_policy_ux::tool_policy_for(self.workspace.locale());
        let (title, hint) = match list {
            PolicyList::Allow => (strings.allow_title, strings.allow_hint),
            PolicyList::Deny => (strings.deny_title, strings.deny_hint),
        };
        let slug = list.id();

        let mut rows = div()
            .flex()
            .flex_wrap()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::HALF))
            .debug_selector(move || format!("settings.tool_policy.{slug}.entries"));
        if entries.is_empty() {
            rows = rows.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .child(strings.list_empty),
            );
        }
        for (index, entry) in entries.iter().enumerate() {
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .max_w_full()
                    .gap(metrics.scale(spacing::HAIRLINE))
                    .pl(metrics.scale(spacing::TIGHT))
                    .rounded(gpui::px(radius::SMALL))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .bg(theme::swatch(palette::CANVAS))
                    .debug_selector(move || format!("settings.tool_policy.{slug}.entry.{index}"))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(crate::app::terminal::monospace_family())
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(SharedString::from(entry.clone())),
                    )
                    .child(
                        components::icon_only_button(Icon::Close, metrics)
                            .flex_none()
                            .id(SharedString::from(format!(
                                "settings.tool_policy.{slug}.remove.{index}"
                            )))
                            .debug_selector(move || {
                                format!("settings.tool_policy.{slug}.remove.{index}")
                            })
                            .tooltip(components::tooltip(strings.list_remove))
                            .on_click(cx.listener(move |view, _event, _window, cx| {
                                view.remove_tool_policy_entry(list, index, cx);
                            })),
                    ),
            );
        }

        let field = self.tool_policy_fields.field(list).clone();
        let add_row = div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || format!("settings.tool_policy.{slug}.input"))
                    .child(field),
            )
            .child(
                components::compact_button(strings.list_add, Variant::Secondary, metrics)
                    .flex_none()
                    .id(SharedString::from(format!(
                        "settings.tool_policy.{slug}.add"
                    )))
                    .debug_selector(move || format!("settings.tool_policy.{slug}.add"))
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.submit_tool_policy_field(list, cx);
                    })),
            );

        let presets = match list {
            PolicyList::Allow => ALLOW_PRESETS,
            PolicyList::Deny => DENY_PRESETS,
        };
        let remaining_presets: Vec<&'static str> = presets
            .iter()
            .copied()
            .filter(|preset| !entries.iter().any(|existing| existing == preset))
            .collect();
        let presets_row = (!remaining_presets.is_empty()).then(|| {
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .w_full()
                .min_w_0()
                .gap(metrics.scale(spacing::HAIRLINE))
                .debug_selector(move || format!("settings.tool_policy.{slug}.presets"))
                .child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .mr(metrics.scale(spacing::HAIRLINE))
                        .child(strings.presets_label),
                );
            for (pidx, preset) in remaining_presets.into_iter().enumerate() {
                row = row.child(
                    components::compact_button(format!("+ {preset}"), Variant::Ghost, metrics)
                        .id(SharedString::from(format!(
                            "settings.tool_policy.{slug}.preset.{pidx}"
                        )))
                        .debug_selector(move || {
                            format!("settings.tool_policy.{slug}.preset.{pidx}")
                        })
                        .on_click(cx.listener(move |view, _event, _window, cx| {
                            let _ = view.add_tool_policy_entry(list, preset, cx);
                        })),
                );
            }
            row
        });
        let feedback = self.tool_policy_fields.feedback(list).cloned();

        let card_id = match list {
            PolicyList::Allow => "tool-policy-allow",
            PolicyList::Deny => "tool-policy-deny",
        };
        self.settings_surface_card(card_id)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .gap(metrics.scale(spacing::HALF))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(title),
                    )
                    .child(
                        self.settings_hint_line(format!("settings.tool_policy.{slug}.hint"), hint),
                    ),
            )
            .child(rows)
            .child(add_row)
            .when_some(feedback, |card, (tone, msg)| {
                card.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(tone.text())
                        .debug_selector(move || format!("settings.tool_policy.{slug}.feedback"))
                        .child(SharedString::from(msg)),
                )
            })
            .children(presets_row)
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_entry;

    #[test]
    fn a_typed_entry_is_trimmed_to_single_spaces_and_a_blank_one_is_dropped() {
        assert_eq!(
            normalize_entry("  git   status \n"),
            Some("git status".to_owned())
        );
        assert_eq!(normalize_entry(" \t "), None);
    }
}
