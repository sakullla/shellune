//! Review the connections that will move, then deploy and retire separately.
use super::*;

const ROW_HEIGHT: f32 = 36.0;
const VISIBLE_ROWS: usize = 3;

#[derive(PartialEq, Eq)]
struct Candidate {
    id: HostId,
    name: String,
    target: String,
}

pub(crate) struct Selection {
    candidates: Arc<[Candidate]>,
    chosen: BTreeSet<HostId>,
    scroll: gpui::UniformListScrollHandle,
    pub(super) version: VaultRecordVersion,
}

impl Selection {
    fn candidates(hosts: &[HostConfig], key: KeyId) -> Arc<[Candidate]> {
        hosts
            .iter()
            .filter(|host| host.managed_key_id() == Some(key))
            .map(|host| Candidate {
                id: host.id(),
                name: host.name().to_owned(),
                target: host.target(),
            })
            .collect()
    }

    pub(super) fn new(hosts: &[HostConfig], key: &ManagedKeyMeta) -> Option<Self> {
        let candidates = Self::candidates(hosts, key.id());
        if candidates.is_empty() || !key.is_live() {
            return None;
        }
        let chosen = candidates.iter().map(|row| row.id).collect();
        Some(Self {
            candidates,
            chosen,
            scroll: Default::default(),
            version: key.version().clone(),
        })
    }

    pub(super) fn current(&self, hosts: &[HostConfig], key: KeyId) -> bool {
        Self::candidates(hosts, key) == self.candidates
    }

    pub(super) fn moving(&self) -> Vec<HostId> {
        self.chosen.iter().copied().collect()
    }

    fn all_chosen(&self) -> bool {
        self.chosen.len() == self.candidates.len()
    }
}

impl ShelluneView {
    fn change_rotation_selection(&mut self, host: Option<HostId>, cx: &mut Context<Self>) {
        if self.security.busy() {
            return;
        }
        let Some(SecurityDialog::RotateKey {
            hosts,
            retire,
            refusal,
            ..
        }) = self.security.dialog.as_mut()
        else {
            return;
        };
        if let Some(id) = host {
            if !hosts.chosen.remove(&id) {
                hosts.chosen.insert(id);
            }
        } else if hosts.all_chosen() {
            hosts.chosen.clear();
        } else {
            hosts
                .chosen
                .extend(hosts.candidates.iter().map(|row| row.id));
        }
        // Even selecting all again must not restore an earlier request to delete.
        if !hosts.all_chosen() {
            *retire = false;
        }
        *refusal = None;
        cx.notify();
    }

    pub(super) fn rotation_targets(
        &self,
        previous: KeyId,
        hosts: &Selection,
        retire: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let strings = self.security_strings();
        let metrics = self.metrics();
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        let count = hosts.candidates.len();
        let chosen = hosts.chosen.len();
        let all = hosts.all_chosen();
        let ref_groups = self.referencing_groups(Some(previous), None);
        let can_retire = all && ref_groups.is_empty();
        let gap = metrics.space(spacing::TIGHT);
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .min_w_0()
            .gap(gap)
            .child(components::form_label(
                format!("{}  {chosen} / {count}", strings.rotate_hosts),
                metrics,
            ))
            .child(self.text_button(
                "security.dialog.rotate.toggle-all".into(),
                if all {
                    strings.clear_choice
                } else {
                    strings.choose_all
                },
                Variant::Ghost,
                cx,
                |view, cx| view.change_rotation_selection(None, cx),
            ));
        let height = metrics.scale(ROW_HEIGHT);
        let view = cx.entity().downgrade();
        let list = gpui::uniform_list(
            "security.dialog.rotate.hosts",
            count,
            move |range, _, app| {
                view.update(app, |view, cx| {
                    let Some(SecurityDialog::RotateKey { hosts, .. }) = &view.security.dialog
                    else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|index| {
                            let row = hosts.candidates.get(index)?;
                            let id = row.id;
                            let selected = hosts.chosen.contains(&id);
                            let selector = format!("security.dialog.rotate.host.{}", row.name);
                            Some(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w_0()
                                    .w_full()
                                    .h(height)
                                    .gap(gap)
                                    .px(gap)
                                    .id(SharedString::from(format!("rotate-{id}")))
                                    .debug_selector(move || selector.clone())
                                    .tooltip(components::tooltip(format!(
                                        "{}\n{}",
                                        row.name, row.target
                                    )))
                                    .cursor_pointer()
                                    .rounded(metrics.radius_small())
                                    .hover(|el| el.bg(theme::swatch(palette::SURFACE_HOVER)))
                                    .child(components::checkbox_box(selected, metrics))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(metrics.label_size())
                                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                            .child(row.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(metrics.caption_size())
                                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                            .child(row.target.clone()),
                                    )
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.change_rotation_selection(Some(id), cx)
                                    })),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            },
        )
        .size_full()
        .track_scroll(hosts.scroll.clone());
        let mut body = div()
            .flex()
            .flex_col()
            .flex_none()
            .min_w_0()
            .w_full()
            .gap(gap)
            .child(header)
            .child(
                div()
                    .relative()
                    .flex()
                    .min_w_0()
                    .w_full()
                    .flex_none()
                    .overflow_hidden()
                    .h(height * count.min(VISIBLE_ROWS) as f32)
                    .debug_selector(|| "security.dialog.rotate.list".to_owned())
                    .child(list)
                    .child(crate::app::scrollbar::for_list(
                        "security.dialog.rotate.scrollbar",
                        &hosts.scroll,
                    )),
            );
        if !ref_groups.is_empty() {
            let headline = copy::fill(
                minimal.vault_used_by_groups,
                &[("count", &ref_groups.len().to_string())],
            );
            let names = ref_groups
                .iter()
                .map(shellune_core::GroupPath::to_canonical)
                .collect::<Vec<_>>()
                .join(", ");
            body = body.child(
                div()
                    .whitespace_normal()
                    .min_w_0()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Warning.text())
                    .debug_selector(|| "security.dialog.rotate.groups".to_owned())
                    .child(SharedString::from(format!("{headline}: {names}"))),
            );
        }
        let retire_tip = if !ref_groups.is_empty() {
            copy::fill(
                minimal.vault_used_by_groups,
                &[("count", &ref_groups.len().to_string())],
            )
        } else {
            strings.rotate_all_required.to_owned()
        };
        body = body.child(
            checkbox(
                "security.dialog.rotate.retire",
                strings.rotate_retire,
                retire,
                metrics,
            )
            .when(can_retire, |el| {
                el.on_click(cx.listener(|view, _, _, cx| view.security_toggle_retire(cx)))
            })
            .when(!can_retire, |el| {
                el.opacity(0.5)
                    .cursor_default()
                    .tooltip(components::tooltip(retire_tip))
            }),
        );
        let hint = if retire {
            strings.rotate_immediate_warning
        } else if can_retire {
            strings.rotate_stage1_hint
        } else {
            strings.rotate_all_required
        };
        body.child(
            div()
                .whitespace_normal()
                .min_w_0()
                .text_size(metrics.caption_size())
                .text_color(if retire {
                    Tone::Danger.text()
                } else {
                    theme::swatch(palette::TEXT_SECONDARY)
                })
                .debug_selector(|| "security.dialog.rotate.hint".to_owned())
                .child(hint),
        )
    }

    fn retirement_problem(&self, pending: &PendingKeyRotation) -> Option<String> {
        let strings = self.security_strings();
        let content = self.security.content.as_ref();
        if content
            .and_then(|v| v.key(pending.new_key))
            .is_none_or(|key| {
                !key.meta().is_live() || key.meta().public_key() != pending.public_key
            })
            || content
                .and_then(|v| v.key(pending.previous_key))
                .is_none_or(|key| !key.meta().is_live())
        {
            return Some(strings.rotate_key_changed.to_owned());
        }
        let remaining_hosts = self
            .book
            .hosts()
            .iter()
            .filter(|host| host.managed_key_id() == Some(pending.previous_key))
            .count();
        let remaining_groups = self.referencing_groups(Some(pending.previous_key), None);
        let remaining = remaining_hosts + remaining_groups.len();
        (remaining > 0).then(|| {
            let base = copy::fill(
                strings.rotate_remaining,
                &[("count", &remaining.to_string())],
            );
            if remaining_groups.is_empty() {
                base
            } else {
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let group_note = copy::fill(
                    minimal.vault_used_by_groups,
                    &[("count", &remaining_groups.len().to_string())],
                );
                let names = remaining_groups
                    .iter()
                    .map(shellune_core::GroupPath::to_canonical)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{base} · {group_note} ({names})")
            }
        })
    }

    /// The second stage only retires an unused key. It cannot unbind other
    /// connections, including ones added after the move.
    fn retire_rotated_key(&mut self, cx: &mut Context<Self>) {
        if self.security.busy() || self.security.lock.locked {
            return;
        }
        let Some(pending) = self.security.pending_rotation.as_ref() else {
            return;
        };
        if let Some(problem) = self.retirement_problem(pending) {
            self.security_set_notice(Tone::Warning, problem, cx);
            return;
        }
        let old = pending.previous_key;
        let new = pending.new_key;
        let public = pending.public_key.clone();
        let strings = self.security_strings();
        self.security_run(
            Box::new(move |content, hosts, _| {
                let current = content
                    .key(new)
                    .is_some_and(|key| key.meta().is_live() && key.meta().public_key() == public);
                let has_references = hosts.iter().any(|host| host.managed_key_id() == Some(old))
                    || content
                        .references()
                        .iter()
                        .any(|reference| reference.managed_key_id() == Some(old));
                if !current
                    || has_references
                    || !content.remove_key(old).map_err(|e| e.to_string())?
                {
                    return Err(strings.rotate_key_changed.to_owned());
                }
                Ok(SecurityChange::Save {
                    report: SecurityReport::RotationRetired,
                    records: Vec::new(),
                })
            }),
            cx,
        );
    }

    pub(super) fn security_rotation_result(&self, public_key: &str, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.security_strings();
        let pending = self.security.pending_rotation.as_ref();
        let problem = pending.and_then(|p| self.retirement_problem(p));
        let blocked = self.security.busy() || problem.is_some();
        let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
        let rotated_key_id = pending.map(|p| p.new_key).or_else(|| {
            self.security.content().and_then(|vault| {
                vault
                    .keys()
                    .find(|k| k.meta().is_live() && k.meta().public_key() == public_key)
                    .map(|k| k.meta().id())
            })
        });
        let previous_key = pending.map(|p| p.previous_key);
        let copy = public_key.to_owned();
        let gap = metrics.space(spacing::TIGHT);
        let mut actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(gap)
            .when_some(rotated_key_id, |row, key_id| {
                row.child(
                    components::compact_button(minimal.deploy_key_action, Variant::Ghost, metrics)
                        .id("security.rotation.deploy")
                        .debug_selector(|| "security.rotation.deploy".to_owned())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let preselected: Vec<HostId> = view
                                .book
                                .hosts()
                                .iter()
                                .filter(|h| {
                                    let eff_key = shellune_core::resolve_effective_host(
                                        h,
                                        &view.groups,
                                        shellune_core::GlobalHostDefaults::default(),
                                    )
                                    .managed_key_id;
                                    eff_key == Some(key_id)
                                        || (previous_key.is_some()
                                            && h.managed_key_id().is_none()
                                            && eff_key == previous_key)
                                })
                                .map(HostConfig::id)
                                .collect();
                            view.open_deploy_key_modal(Some(key_id), preselected, cx);
                        })),
                )
            })
            .child(
                components::compact_button(strings.copy_public_key, Variant::Ghost, metrics)
                    .id("security.rotation.copy")
                    .debug_selector(|| "security.rotation.copy".to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.copy_text_with_feedback(copy.clone(), "security.rotation.copy", cx)
                    })),
            );
        if pending.is_some() {
            let state = if blocked {
                ControlState::Disabled
            } else {
                ControlState::Resting
            };
            actions = actions.child(
                components::compact_button_with_state(
                    strings.rotate_retire_old_action,
                    Variant::Danger,
                    state,
                    metrics,
                )
                .id("security.rotation.retire-old")
                .debug_selector(|| "security.rotation.retire-old".to_owned())
                .when(!blocked, |el| {
                    el.on_click(cx.listener(|view, _, _, cx| view.retire_rotated_key(cx)))
                }),
            );
        }
        actions = actions.child(
            components::compact_button(
                if pending.is_some() {
                    strings.rotate_keep_old_action
                } else {
                    strings.close
                },
                Variant::Ghost,
                metrics,
            )
            .id("security.rotation.dismiss")
            .debug_selector(|| "security.rotation.dismiss".to_owned())
            .when(!self.security.busy(), |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    this.security.rotation_public_key = None;
                    this.security.pending_rotation = None;
                    cx.notify();
                }))
            }),
        );
        // The page's one solid button stays "New password": what a rotation left behind is
        // a note above the list, told from it by the hairline under it.
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap(gap)
            .pb(metrics.space(spacing::SNUG))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(|| "security.rotation.result".to_owned())
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap(gap)
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(strings.rotate_public),
                    )
                    .child(actions),
            )
            .child(
                components::copy_on_click(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .font_family(crate::app::terminal::monospace_family())
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .debug_selector(|| "security.rotation.public".to_owned()),
                    public_key.to_owned(),
                )
                .child(public_key.to_owned()),
            )
            .when_some(problem, |el, message| {
                el.child(
                    div()
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .whitespace_normal()
                        .debug_selector(|| "security.rotation.blocked".to_owned())
                        .child(message),
                )
            })
    }
}
