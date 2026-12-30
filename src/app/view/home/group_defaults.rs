//! Per-group inheritable default configuration modal (R5).
//!
//! Opens from a group's context menu (`HomeMenu::Group`) or the Home `…` menu while
//! viewing a group. Every field may be left unset to inherit from enclosing parent
//! groups or global defaults. Saving validates proxy conflicts and jump-chain cycles
//! before writing `groups.json` via [`shellune_storage::GroupService::set_group_defaults`].

use super::*;
use crate::app::hosts::{ConnectionChoice, ConnectionField, GroupDefaultsDraft, ProxyField};
use crate::app::remote::MethodChoice;
use crate::app::text_field::TextField;
use crate::app::view::shell::ModalBehaviour;
use gpui::{Entity, ScrollHandle};
use shellune_core::{
    AuthMethodKind, AutoReconnectConfig, GroupPath, ProxyKind, SshSecurityProfile, TabAccent,
};

const GROUP_DEFAULTS_MODAL_ID: &str = "group.defaults.dialog";
const GROUP_DEFAULTS_WIDTH: f32 = 600.0;

/// Live state for the per-group default configuration dialog (R5).
pub(crate) struct GroupDefaultsModal {
    pub(crate) focus: FocusHandle,
    pub(crate) draft: GroupDefaultsDraft,
    user: Entity<TextField>,
    identity_file: Entity<TextField>,
    jump_filter: Entity<TextField>,
    jump_list_scroll: ScrollHandle,
    proxy_host: Entity<TextField>,
    proxy_port: Entity<TextField>,
    proxy_user: Entity<TextField>,
    proxy_command: Entity<TextField>,
    keepalive_interval: Entity<TextField>,
    keepalive_misses: Entity<TextField>,
    connect_timeout: Entity<TextField>,
    scroll: ScrollHandle,
    pub(crate) error: Option<String>,
}

impl GroupDefaultsModal {
    pub(crate) fn owns_focus(&self, handle: &FocusHandle, cx: &gpui::App) -> bool {
        *handle == self.focus
            || self.user.read(cx).focus_handle() == handle
            || self.identity_file.read(cx).focus_handle() == handle
            || self.jump_filter.read(cx).focus_handle() == handle
            || self.proxy_host.read(cx).focus_handle() == handle
            || self.proxy_port.read(cx).focus_handle() == handle
            || self.proxy_user.read(cx).focus_handle() == handle
            || self.proxy_command.read(cx).focus_handle() == handle
            || self.keepalive_interval.read(cx).focus_handle() == handle
            || self.keepalive_misses.read(cx).focus_handle() == handle
            || self.connect_timeout.read(cx).focus_handle() == handle
    }
}

impl ShelluneView {
    /// Opens the per-group default configuration modal for `path` (R5).
    pub(crate) fn open_group_defaults_dialog(
        &mut self,
        path: GroupPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.home_menu = None;
        self.host_menu = None;
        let existing = self.groups.defaults_for(&path);
        let global_conn = self.connection_defaults();
        let draft = GroupDefaultsDraft::of(path.clone(), existing, global_conn);
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        let parent_hint = path.parent().and_then(|parent| {
            self.groups.effective_user_for(&parent).map(|(u, src)| {
                format!(
                    "{u} · {}",
                    copy::fill(
                        minimal.inherited_from_group,
                        &[("group", &src.to_canonical())]
                    )
                )
            })
        });
        let user_placeholder =
            parent_hint.unwrap_or_else(|| minimal.inherited_use_default.to_owned());
        let inherit_placeholder = minimal.inherited_use_default;

        let user = cx.new(|cx| TextField::with_text(user_placeholder, draft.user(), cx));
        let identity_file =
            cx.new(|cx| TextField::with_text(inherit_placeholder, draft.identity_file(), cx));
        let jump_search_placeholder = copy::ux_for(self.workspace.locale()).host_jump_search;
        let jump_filter = cx.new(|cx| TextField::with_text(jump_search_placeholder, "", cx));
        cx.observe(&jump_filter, |_view, _field, cx| cx.notify())
            .detach();
        let proxy_host = cx.new(|cx| {
            TextField::with_text(
                copy::proxy().host_label,
                draft.proxy().text(ProxyField::Host),
                cx,
            )
        });
        let proxy_port = cx.new(|cx| {
            TextField::with_text(
                copy::proxy().port_label,
                draft.proxy().text(ProxyField::Port),
                cx,
            )
        });
        let proxy_user = cx.new(|cx| {
            TextField::with_text(
                copy::proxy().user_label,
                draft.proxy().text(ProxyField::User),
                cx,
            )
        });
        let proxy_command =
            cx.new(|cx| TextField::with_text(inherit_placeholder, draft.proxy_command(), cx));
        let keepalive_interval = cx.new(|cx| {
            TextField::with_text(
                global_conn.keepalive_interval_secs().to_string(),
                draft.connection().text(ConnectionField::KeepaliveInterval),
                cx,
            )
        });
        let keepalive_misses = cx.new(|cx| {
            TextField::with_text(
                global_conn.keepalive_max_misses().to_string(),
                draft.connection().text(ConnectionField::KeepaliveMisses),
                cx,
            )
        });
        let connect_timeout = cx.new(|cx| {
            TextField::with_text(
                global_conn.connect_timeout_secs().to_string(),
                draft.connection().text(ConnectionField::ConnectTimeout),
                cx,
            )
        });

        let focus = user.read(cx).focus_handle().clone();
        self.group_defaults_modal = Some(GroupDefaultsModal {
            focus: cx.focus_handle(),
            draft,
            user,
            identity_file,
            jump_filter,
            jump_list_scroll: ScrollHandle::new(),
            proxy_host,
            proxy_port,
            proxy_user,
            proxy_command,
            keepalive_interval,
            keepalive_misses,
            connect_timeout,
            scroll: ScrollHandle::new(),
            error: None,
        });
        window.focus(&focus);
        cx.notify();
    }

    /// Closes the group defaults modal without saving.
    pub(crate) fn close_group_defaults_dialog(&mut self, cx: &mut Context<Self>) {
        if self.group_defaults_modal.take().is_some() {
            self.restore_focus_pending = true;
            cx.notify();
        }
    }

    /// Copies live text inputs back into the group defaults draft.
    fn sync_group_defaults_inputs(&mut self, cx: &gpui::App) {
        let Some(modal) = self.group_defaults_modal.as_mut() else {
            return;
        };
        modal.draft.set_user(modal.user.read(cx).text().to_owned());
        modal
            .draft
            .set_identity_file(modal.identity_file.read(cx).text().to_owned());
        modal.draft.proxy_mut().set_text(
            ProxyField::Host,
            modal.proxy_host.read(cx).text().to_owned(),
        );
        modal.draft.proxy_mut().set_text(
            ProxyField::Port,
            modal.proxy_port.read(cx).text().to_owned(),
        );
        modal.draft.proxy_mut().set_text(
            ProxyField::User,
            modal.proxy_user.read(cx).text().to_owned(),
        );
        modal
            .draft
            .set_proxy_command(modal.proxy_command.read(cx).text().to_owned());
        modal.draft.connection_mut().set_text(
            ConnectionField::KeepaliveInterval,
            modal.keepalive_interval.read(cx).text().to_owned(),
        );
        modal.draft.connection_mut().set_text(
            ConnectionField::KeepaliveMisses,
            modal.keepalive_misses.read(cx).text().to_owned(),
        );
        modal.draft.connection_mut().set_text(
            ConnectionField::ConnectTimeout,
            modal.connect_timeout.read(cx).text().to_owned(),
        );
    }

    /// Validates and persists the group defaults modal via `GroupService::set_group_defaults` (R5).
    pub(crate) fn submit_group_defaults_dialog(&mut self, cx: &mut Context<Self>) {
        if self.refuse_save_while_unreadable(cx) {
            return;
        }
        self.sync_group_defaults_inputs(cx);
        let Some(modal) = self.group_defaults_modal.as_ref() else {
            return;
        };
        let path = modal.draft.path().clone();
        let built = match modal
            .draft
            .build_and_validate(self.book.hosts(), &self.groups)
        {
            Ok(built) => built,
            Err(reason) => {
                if let Some(modal) = self.group_defaults_modal.as_mut() {
                    modal.error = Some(reason);
                }
                cx.notify();
                return;
            }
        };
        let service = shellune_storage::GroupService::at(self.store.root());
        // Ensure the group exists in the saved GroupBook before attaching defaults.
        let mut base = self.groups.clone();
        if !base.contains(&path) {
            match service.create_group(&base, &path) {
                Ok(created) => base = created,
                Err(error) => {
                    if let Some(modal) = self.group_defaults_modal.as_mut() {
                        modal.error = Some(error.to_string());
                    }
                    cx.notify();
                    return;
                }
            }
        }
        match service.set_group_defaults(&base, &path, built.clone()) {
            Ok(next_groups) => {
                self.groups = next_groups;
                self.group_problem = None;
                self.note_data_changed(cx);
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let template = if built.is_some() {
                    minimal.group_defaults_saved
                } else {
                    minimal.group_defaults_cleared
                };
                self.hosts.set_message(
                    copy::fill(template, &[("group", &path.to_canonical())]),
                    false,
                );
                self.group_defaults_modal = None;
                self.restore_focus_pending = true;
                cx.notify();
            }
            Err(error) => {
                if let Some(modal) = self.group_defaults_modal.as_mut() {
                    modal.error = Some(error.to_string());
                }
                cx.notify();
            }
        }
    }

    /// Clears all configured defaults for the active group and persists immediately (R5).
    pub(crate) fn clear_group_defaults_dialog(&mut self, cx: &mut Context<Self>) {
        if self.refuse_save_while_unreadable(cx) {
            return;
        }
        let Some(path) = self
            .group_defaults_modal
            .as_ref()
            .map(|modal| modal.draft.path().clone())
        else {
            return;
        };
        if !self.groups.contains(&path) {
            self.group_defaults_modal = None;
            self.restore_focus_pending = true;
            cx.notify();
            return;
        }
        let service = shellune_storage::GroupService::at(self.store.root());
        match service.set_group_defaults(&self.groups, &path, None) {
            Ok(next_groups) => {
                self.groups = next_groups;
                self.group_problem = None;
                self.note_data_changed(cx);
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                self.hosts.set_message(
                    copy::fill(
                        minimal.group_defaults_cleared,
                        &[("group", &path.to_canonical())],
                    ),
                    false,
                );
                self.group_defaults_modal = None;
                self.restore_focus_pending = true;
                cx.notify();
            }
            Err(error) => {
                if let Some(modal) = self.group_defaults_modal.as_mut() {
                    modal.error = Some(error.to_string());
                }
                cx.notify();
            }
        }
    }

    /// Renders the per-group default configuration overlay when open (R5).
    pub(in crate::app::view) fn group_defaults_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let modal = self.group_defaults_modal.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let ux = copy::ux();
        let locale = self.workspace.locale();
        let minimal = copy::minimal_ux::minimal_ux_for(locale);
        let sec_strings = self.security_strings();
        let proxy_strings = copy::proxy_for(locale);
        let zh = locale == copy::Locale::Chinese;
        let path = modal.draft.path();
        let title = copy::fill(
            minimal.group_defaults_title,
            &[("group", &path.to_canonical())],
        );

        let (header, subtitle) = self.modal_header(
            title,
            Some(minimal.group_defaults_subtitle.to_owned()),
            "group.defaults.close",
            cx,
            |this, cx| this.close_group_defaults_dialog(cx),
        );

        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.space(spacing::BASE))
            .debug_selector(|| "group.defaults.body".to_owned());

        if let Some(reason) = &modal.error {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "group.defaults.error".to_owned())
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(reason.clone())),
            );
        }

        // 1. Login user
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(components::form_label(strings.host_field_user, metrics))
                .child(
                    div()
                        .debug_selector(|| "group.defaults.user".to_owned())
                        .child(modal.user.clone()),
                ),
        );

        // 2. Authentication method + Vault key / credential / identity file
        let auth_choice = modal.draft.auth();
        let mut auth_row = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.auth".to_owned());
        auth_row = auth_row.child(
            components::segment(
                minimal.inherited_use_default,
                auth_choice.is_none(),
                metrics,
            )
            .id("group.defaults.auth.inherit")
            .debug_selector(|| "group.defaults.auth.inherit".to_owned())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(m) = this.group_defaults_modal.as_mut() {
                    m.draft.set_auth(None);
                    m.error = None;
                    cx.notify();
                }
            })),
        );
        for method in MethodChoice::ALL {
            let kind = method.kind();
            let chosen = auth_choice == Some(kind);
            let selector = format!("group.defaults.auth.{kind:?}");
            auth_row = auth_row.child(
                components::segment(method.label(strings), chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.set_auth(Some(kind));
                            m.error = None;
                            cx.notify();
                        }
                    })),
            );
        }
        let mut auth_section = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .child(components::form_section(strings.host_auth_title, metrics))
            .child(auth_row);

        // Vault key selector when ManagedKey / Auto / Inherit
        let show_managed_key = auth_choice.is_none_or(AuthMethodKind::supports_managed_key);
        if show_managed_key && let Some(vault) = self.security.content() {
            let live_keys: Vec<_> = vault
                .keys()
                .filter(|k| k.meta().is_live())
                .map(|k| (k.meta().id(), k.meta().name().to_owned()))
                .collect();
            if !live_keys.is_empty() {
                let current_key = modal.draft.managed_key_id();
                let mut keys_row = components::segmented_lines(metrics)
                    .debug_selector(|| "group.defaults.key".to_owned());
                keys_row = keys_row.child(
                    components::segment(
                        minimal.inherited_use_default,
                        current_key.is_none(),
                        metrics,
                    )
                    .id("group.defaults.key.inherit")
                    .debug_selector(|| "group.defaults.key.inherit".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.set_managed_key_id(None);
                            cx.notify();
                        }
                    })),
                );
                for (idx, (key_id, key_name)) in live_keys.into_iter().enumerate() {
                    let chosen = current_key == Some(key_id);
                    let selector = format!("group.defaults.key.{idx}");
                    keys_row = keys_row.child(
                        components::segment(key_name, chosen, metrics)
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = this.group_defaults_modal.as_mut() {
                                    m.draft.set_managed_key_id(Some(key_id));
                                    cx.notify();
                                }
                            })),
                    );
                }
                auth_section = auth_section.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(components::form_label(sec_strings.host_key_pick, metrics))
                        .child(keys_row),
                );
            }
        }

        // Vault shared credential selector when Password / Auto / Inherit
        let show_credential = auth_choice
            .is_none_or(|k| matches!(k, AuthMethodKind::Password | AuthMethodKind::Auto));
        if show_credential && let Some(vault) = self.security.content() {
            let live_creds: Vec<_> = vault
                .credentials()
                .filter(|c| c.meta().is_live())
                .map(|c| (c.meta().id(), c.meta().name().to_owned()))
                .collect();
            if !live_creds.is_empty() {
                let current_cred = modal.draft.credential_id();
                let mut creds_row = components::segmented_lines(metrics)
                    .debug_selector(|| "group.defaults.credential".to_owned());
                creds_row = creds_row.child(
                    components::segment(
                        minimal.inherited_use_default,
                        current_cred.is_none(),
                        metrics,
                    )
                    .id("group.defaults.credential.inherit")
                    .debug_selector(|| "group.defaults.credential.inherit".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.set_credential_id(None);
                            cx.notify();
                        }
                    })),
                );
                for (idx, (cred_id, cred_name)) in live_creds.into_iter().enumerate() {
                    let chosen = current_cred == Some(cred_id);
                    let selector = format!("group.defaults.credential.{idx}");
                    creds_row = creds_row.child(
                        components::segment(cred_name, chosen, metrics)
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = this.group_defaults_modal.as_mut() {
                                    m.draft.set_credential_id(Some(cred_id));
                                    cx.notify();
                                }
                            })),
                    );
                }
                auth_section = auth_section.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(metrics.space(spacing::HAIRLINE))
                        .child(components::form_label(
                            sec_strings.host_credential_pick,
                            metrics,
                        ))
                        .child(creds_row),
                );
            }
        }

        // Identity file path when KeyFile / EncryptedKeyFile / Auto / Inherit
        if auth_choice.is_none_or(|k| {
            matches!(
                k,
                AuthMethodKind::KeyFile | AuthMethodKind::EncryptedKeyFile | AuthMethodKind::Auto
            )
        }) {
            auth_section = auth_section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(components::form_label(strings.host_field_identity, metrics))
                    .child(
                        div()
                            .debug_selector(|| "group.defaults.identity".to_owned())
                            .child(modal.identity_file.clone()),
                    ),
            );
        }
        body = body.child(auth_section);

        // 3. Jump hosts & Proxy
        let jumps = modal.draft.jumps();
        let jump_mode_inherit = jumps.is_none();
        let jump_mode_direct = jumps.is_some_and(<[HostId]>::is_empty);
        let mut jump_section = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .debug_selector(|| "group.defaults.jumps".to_owned())
            .child(components::form_section(ux.host_group_route, metrics))
            .child(
                components::segmented_lines(metrics)
                    .child(
                        components::segment(
                            minimal.inherited_use_default,
                            jump_mode_inherit,
                            metrics,
                        )
                        .id("group.defaults.jumps.inherit")
                        .debug_selector(|| "group.defaults.jumps.inherit".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(m) = this.group_defaults_modal.as_mut() {
                                m.draft.set_jumps(None);
                                m.error = None;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        components::segment(
                            if zh {
                                "直连（无跳板）"
                            } else {
                                "Direct (no jump)"
                            },
                            jump_mode_direct,
                            metrics,
                        )
                        .id("group.defaults.jumps.direct")
                        .debug_selector(|| "group.defaults.jumps.direct".to_owned())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(m) = this.group_defaults_modal.as_mut() {
                                m.draft.set_jumps(Some(Vec::new()));
                                m.error = None;
                                cx.notify();
                            }
                        })),
                    ),
            );
        if let Some(hop_ids) = jumps {
            for (idx, hop_id) in hop_ids.iter().enumerate() {
                let name = self
                    .book
                    .host(*hop_id)
                    .map_or_else(|| hop_id.to_string(), |h| h.name().to_owned());
                jump_section = jump_section.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(metrics.space(spacing::TIGHT))
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .rounded(metrics.radius_small())
                        .bg(theme::swatch_over(palette::SURFACE_HOVER, palette::OVERLAY))
                        .debug_selector(move || format!("group.defaults.jump.hop.{idx}"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(metrics.label_size())
                                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                .child(SharedString::from(format!("{}. {name}", idx + 1))),
                        )
                        .child(
                            components::icon_only_button(Icon::Close, metrics)
                                .id(SharedString::from(format!(
                                    "group.defaults.jump.remove.{idx}"
                                )))
                                .debug_selector(move || format!("group.defaults.jump.remove.{idx}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(m) = this.group_defaults_modal.as_mut() {
                                        m.draft.remove_jump(idx);
                                        m.error = None;
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }
        }
        let available_hops: Vec<(HostId, String, String)> = self
            .book
            .hosts()
            .iter()
            .filter(|h| !jumps.is_some_and(|list| list.contains(&h.id())))
            .map(|h| (h.id(), h.name().to_owned(), self.saved_ssh_target(h)))
            .collect();
        if !available_hops.is_empty() {
            let query = modal.jump_filter.read(cx).text().trim().to_lowercase();
            let filtered_hops: Vec<(HostId, String, String)> = available_hops
                .into_iter()
                .filter(|(_, name, target)| {
                    query.is_empty()
                        || name.to_lowercase().contains(&query)
                        || target.to_lowercase().contains(&query)
                })
                .collect();
            let mut picker = div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .debug_selector(|| "group.defaults.jump.search".to_owned())
                        .child(modal.jump_filter.clone()),
                );
            if filtered_hops.is_empty() {
                picker = picker.child(
                    div()
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .debug_selector(|| "group.defaults.jump.none".to_owned())
                        .child(ux.host_jump_no_match),
                );
            } else {
                let hover = theme::swatch(palette::SURFACE_HOVER);
                let mut list = div()
                    .id("group.defaults.jump.options")
                    .debug_selector(|| "group.defaults.jump.options".to_owned())
                    .flex()
                    .flex_col()
                    .gap(px(components::HAIRLINE_WIDTH))
                    .w_full()
                    .p(metrics.space(spacing::HAIRLINE))
                    .rounded(metrics.radius_small())
                    .bg(theme::swatch(palette::CANVAS))
                    .border_1()
                    .border_color(theme::swatch(palette::BORDER))
                    .max_h(metrics.scale(168.0))
                    .overflow_y_scroll()
                    .track_scroll(&modal.jump_list_scroll);
                for (idx, (hop_id, hop_name, hop_target)) in filtered_hops.into_iter().enumerate() {
                    let selector = format!("group.defaults.jump.add.{idx}");
                    list = list.child(
                        div()
                            .id(SharedString::from(selector.clone()))
                            .debug_selector(move || selector.clone())
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(metrics.space(spacing::TIGHT))
                            .h(metrics.compact_control_height())
                            .px(metrics.space(spacing::TIGHT))
                            .rounded(metrics.radius_small())
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .child(icons::icon(
                                Icon::Plus,
                                metrics.small_icon_size(),
                                theme::swatch(palette::TEXT_MUTED),
                            ))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(metrics.scale(200.0))
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(SharedString::from(hop_name)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(crate::app::terminal::monospace_family())
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_MUTED))
                                    .child(SharedString::from(hop_target)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = this.group_defaults_modal.as_mut() {
                                    m.draft.add_jump(hop_id);
                                    m.error = None;
                                    cx.notify();
                                }
                            })),
                    );
                }
                picker = picker.child(div().relative().w_full().child(list).child(
                    crate::app::scrollbar::bar(
                        "group.defaults.jump.scrollbar",
                        modal.jump_list_scroll.clone(),
                    ),
                ));
            }
            jump_section = jump_section.child(picker);
        }

        // Proxy kind & fields + ProxyCommand
        let proxy_kind = modal.draft.proxy().kind();
        let mut proxy_kinds = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.proxy.kind".to_owned());
        proxy_kinds = proxy_kinds.child(
            components::segment(minimal.inherited_use_default, proxy_kind.is_none(), metrics)
                .id("group.defaults.proxy.inherit")
                .debug_selector(|| "group.defaults.proxy.inherit".to_owned())
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(m) = this.group_defaults_modal.as_mut() {
                        m.draft.proxy_mut().set_kind(None);
                        m.error = None;
                        cx.notify();
                    }
                })),
        );
        for kind in ProxyKind::ALL {
            let chosen = proxy_kind == Some(kind);
            let selector = format!("group.defaults.proxy.{kind:?}");
            proxy_kinds = proxy_kinds.child(
                components::segment(kind.label(), chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.proxy_mut().set_kind(Some(kind));
                            let port = m.draft.proxy().text(ProxyField::Port).to_owned();
                            m.proxy_port.update(cx, |f, cx| f.set_text(port, cx));
                            m.error = None;
                            cx.notify();
                        }
                    })),
            );
        }
        jump_section = jump_section
            .child(components::form_label(proxy_strings.section, metrics))
            .child(proxy_kinds);
        if proxy_kind.is_some() {
            jump_section = jump_section.child(
                components::form_row(metrics)
                    .child(
                        components::form_cell(0.55, components::FORM_FIELD_MIN_WIDTH, metrics)
                            .child(modal.proxy_host.clone()),
                    )
                    .child(
                        components::form_cell(0.2, 80.0, metrics).child(modal.proxy_port.clone()),
                    )
                    .child(
                        components::form_cell(0.25, 100.0, metrics).child(modal.proxy_user.clone()),
                    ),
            );
        }
        jump_section = jump_section.child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(components::form_label(strings.host_proxy_label, metrics))
                .child(
                    div()
                        .debug_selector(|| "group.defaults.proxy_command".to_owned())
                        .child(modal.proxy_command.clone()),
                ),
        );
        body = body.child(jump_section);

        // 4. Connection policy, Security profile & Auto-reconnect
        let conn_choice = modal.draft.connection().choice();
        let mut conn_row = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.connection".to_owned());
        for choice in ConnectionChoice::ALL {
            let chosen = conn_choice == choice;
            let selector = format!("group.defaults.connection.{}", choice.id());
            conn_row = conn_row.child(
                components::segment(choice.label(ux), chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.connection_mut().set_choice(choice);
                            m.error = None;
                            cx.notify();
                        }
                    })),
            );
        }
        let mut policy_section = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::TIGHT))
            .child(components::form_section(ux.host_connection_title, metrics))
            .child(conn_row);
        if conn_choice == ConnectionChoice::Override {
            policy_section = policy_section.child(
                components::form_row(metrics)
                    .child(
                        components::form_cell(1.0, 100.0, metrics)
                            .child(components::form_label(
                                ConnectionField::KeepaliveInterval.label(ux),
                                metrics,
                            ))
                            .child(modal.keepalive_interval.clone()),
                    )
                    .child(
                        components::form_cell(1.0, 100.0, metrics)
                            .child(components::form_label(
                                ConnectionField::KeepaliveMisses.label(ux),
                                metrics,
                            ))
                            .child(modal.keepalive_misses.clone()),
                    )
                    .child(
                        components::form_cell(1.0, 100.0, metrics)
                            .child(components::form_label(
                                ConnectionField::ConnectTimeout.label(ux),
                                metrics,
                            ))
                            .child(modal.connect_timeout.clone()),
                    ),
            );
        }

        // SSH security profile
        let current_profile = modal.draft.security_profile();
        let profile_choices = [
            (None, "inherit", minimal.inherited_use_default),
            (
                Some(SshSecurityProfile::Modern),
                "modern",
                sec_strings.ssh_profile_modern,
            ),
            (
                Some(SshSecurityProfile::StrictPostQuantum),
                "strict_pq",
                sec_strings.ssh_profile_strict_pq,
            ),
            (
                Some(SshSecurityProfile::LegacyCompat),
                "legacy",
                sec_strings.ssh_profile_legacy,
            ),
        ];
        let mut profile_row = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.profile".to_owned());
        for (value, id_part, label) in profile_choices {
            let chosen = current_profile == value;
            let selector = format!("group.defaults.profile.{id_part}");
            profile_row = profile_row.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.set_security_profile(value);
                            cx.notify();
                        }
                    })),
            );
        }
        policy_section = policy_section
            .child(components::form_label(
                sec_strings.ssh_profile_title,
                metrics,
            ))
            .child(profile_row);

        // Auto-reconnect
        let global_reconnect = self.auto_reconnect_config();
        let reconnect_mode = match modal.draft.auto_reconnect() {
            None => 0usize,
            Some(cfg) if cfg.enabled => 1,
            Some(_) => 2,
        };
        let reconnect_choices = [
            (0usize, "inherit", minimal.inherited_use_default),
            (1, "enabled", if zh { "开启" } else { "Enabled" }),
            (2, "disabled", if zh { "关闭" } else { "Disabled" }),
        ];
        let mut reconnect_row = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.reconnect".to_owned());
        for (idx, id_part, label) in reconnect_choices {
            let chosen = reconnect_mode == idx;
            let selector = format!("group.defaults.reconnect.{id_part}");
            reconnect_row = reconnect_row.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            let next = (idx != 0).then_some(AutoReconnectConfig {
                                enabled: idx == 1,
                                ..global_reconnect
                            });
                            m.draft.set_auto_reconnect(next);
                            cx.notify();
                        }
                    })),
            );
        }
        policy_section = policy_section
            .child(components::form_label(
                if zh {
                    "断线自动重连"
                } else {
                    "Auto-reconnect on drop"
                },
                metrics,
            ))
            .child(reconnect_row);
        body = body.child(policy_section);

        // 5. Default tab accent color
        let chosen_accent = modal.draft.accent_color();
        let mut accents = components::segmented_lines(metrics)
            .debug_selector(|| "group.defaults.accent".to_owned());
        accents = accents.child(
            components::segment(
                minimal.inherited_use_default,
                chosen_accent.is_none(),
                metrics,
            )
            .id("group.defaults.accent.inherit")
            .debug_selector(|| "group.defaults.accent.inherit".to_owned())
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(m) = this.group_defaults_modal.as_mut() {
                    m.draft.set_accent_color(None);
                    cx.notify();
                }
            })),
        );
        for accent in TabAccent::ALL {
            let chosen = chosen_accent == Some(accent);
            let label = copy::tab_accent_label(accent, locale);
            let selector = format!("group.defaults.accent.{accent:?}");
            accents = accents.child(
                components::segment(label, chosen, metrics)
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = this.group_defaults_modal.as_mut() {
                            m.draft.set_accent_color(Some(accent));
                            cx.notify();
                        }
                    })),
            );
        }
        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .child(components::form_label(strings.tab_accent_label, metrics))
                .child(accents),
        );

        let has_saved_defaults = self.groups.defaults_for(path).is_some();
        let footer = components::modal_footer(metrics)
            .when(has_saved_defaults, |footer| {
                footer.child(
                    components::compact_button(
                        minimal.group_defaults_clear,
                        Variant::Ghost,
                        metrics,
                    )
                    .id("group.defaults.clear")
                    .debug_selector(|| "group.defaults.clear".to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_group_defaults_dialog(cx);
                    })),
                )
            })
            .child(div().flex_1())
            .child(self.dialog_button(
                "group.defaults.cancel".into(),
                strings.host_cancel,
                Variant::Soft,
                cx,
                |this, cx| this.close_group_defaults_dialog(cx),
            ))
            .child(self.dialog_button(
                "group.defaults.save".into(),
                strings.host_save,
                Variant::Primary,
                cx,
                |this, cx| this.submit_group_defaults_dialog(cx),
            ));

        Some(
            self.modal_with(
                window,
                GROUP_DEFAULTS_MODAL_ID,
                GROUP_DEFAULTS_WIDTH,
                ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                ModalBehaviour {
                    scroll: Some(modal.scroll.clone()),
                    dismiss: Some(Box::new(cx.listener(|this, _, _, cx| {
                        this.close_group_defaults_dialog(cx);
                    }))),
                    ..Default::default()
                },
            )
            .track_focus(&modal.focus)
            .on_key_down(cx.listener(
                |this, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "escape"
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                    {
                        this.close_group_defaults_dialog(cx);
                        cx.stop_propagation();
                    }
                },
            )),
        )
    }
}
