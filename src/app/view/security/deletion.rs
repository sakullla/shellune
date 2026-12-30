//! Review the exact vault record and connections before a destructive change.
use super::*;

const CONNECTION_HEIGHT: f32 = 48.0;
const VISIBLE_CONNECTIONS: usize = 4;

#[derive(Clone, PartialEq, Eq)]
struct Identity {
    version: VaultRecordVersion,
    name: String,
    detail: String,
}

impl Identity {
    fn read(vault: &VaultContent, record: SecurityRecord) -> Option<Self> {
        let (version, name, detail) = match record {
            SecurityRecord::Key(id) => {
                let meta = vault.key(id)?.meta();
                if !meta.is_live() {
                    return None;
                }
                (meta.version(), meta.name(), meta.fingerprint())
            }
            SecurityRecord::Credential(id) => {
                let meta = vault.credential(id)?.meta();
                if !meta.is_live() {
                    return None;
                }
                (meta.version(), meta.name(), meta.user().unwrap_or_default())
            }
        };
        Some(Self {
            version: version.clone(),
            name: name.to_owned(),
            detail: detail.to_owned(),
        })
    }
}

#[derive(PartialEq, Eq)]
struct Affected {
    id: HostId,
    name: String,
    target: String,
    usage: catalog::Usage,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DeleteImpact {
    record: SecurityRecord,
    identity: Identity,
    affected: Arc<[Affected]>,
    affected_groups: Arc<[shellune_core::GroupPath]>,
}

impl ShelluneView {
    fn delete_impact(&self, record: SecurityRecord) -> Option<DeleteImpact> {
        if self.security.lock.locked {
            return None;
        }
        let identity = Identity::read(self.security.content.as_ref()?, record)?;
        let (records, groups) = match record {
            SecurityRecord::Key(id) => (
                self.referencing_records(Some(id), None),
                self.referencing_groups(Some(id), None),
            ),
            SecurityRecord::Credential(id) => (
                self.referencing_records(None, Some(id)),
                self.referencing_groups(None, Some(id)),
            ),
        };
        let affected = records
            .iter()
            .map(|entry| Affected {
                id: entry.id(),
                name: entry.name().to_owned(),
                target: format!("{} · {}", entry.protocol().label(), entry.target()),
                usage: record.usage(entry),
            })
            .collect();
        Some(DeleteImpact {
            record,
            identity,
            affected,
            affected_groups: groups.into(),
        })
    }

    pub(super) fn ask_delete_record(&mut self, record: SecurityRecord, cx: &mut Context<Self>) {
        let Some(impact) = self.delete_impact(record) else {
            self.security_set_notice(
                Tone::Warning,
                self.security_strings().delete_unavailable.to_owned(),
                cx,
            );
            return;
        };
        self.security_reset_reveal();
        self.security.dialog = Some(SecurityDialog::DeleteRecord {
            impact,
            scroll: Default::default(),
            refusal: None,
        });
    }

    pub(super) fn submit_delete_record(&mut self, cx: &mut Context<Self>) {
        let Some(SecurityDialog::DeleteRecord { impact, .. }) = self.security.dialog.as_ref()
        else {
            return;
        };
        let strings = self.security_strings();
        let Some(current) = self.delete_impact(impact.record) else {
            self.security_close_dialog(cx);
            self.security_set_notice(Tone::Warning, strings.delete_unavailable.to_owned(), cx);
            return;
        };
        // A connection may have been bound in another window while the review was open.
        if *impact != current {
            self.security.dialog = Some(SecurityDialog::DeleteRecord {
                impact: current,
                scroll: Default::default(),
                refusal: Some(strings.delete_changed.to_owned()),
            });
            cx.notify();
            return;
        }
        self.security_run(
            Box::new(move |content, hosts, connections| {
                // The worker reopens the vault from disk. Never delete a newer revision.
                if Identity::read(content, current.record).as_ref() != Some(&current.identity) {
                    return Err(strings.delete_unavailable.to_owned());
                }
                security_delete(content, hosts, connections, current.record)
            }),
            cx,
        );
    }

    pub(super) fn security_delete_body(
        &self,
        impact: &DeleteImpact,
        scroll: &gpui::UniformListScrollHandle,
        refusal: Option<&String>,
        cx: &mut Context<Self>,
    ) -> (&'static str, Div) {
        let strings = self.security_strings();
        let metrics = self.metrics();
        let (title, selector) = match impact.record {
            SecurityRecord::Key(_) => (strings.delete_key_title, "security.dialog.delete-key"),
            SecurityRecord::Credential(_) => (
                strings.delete_credential_title,
                "security.dialog.delete-credential",
            ),
        };
        let detail = &impact.identity.detail;
        let mut body = self
            .security_dialog_body(selector, cx)
            .when_some(refusal, |el, reason| {
                el.child(security_refusal_banner(reason.clone(), metrics))
            })
            .child(
                components::dialog_subject(metrics)
                    .gap(metrics.space(spacing::HALF))
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(
                        div()
                            .text_size(metrics.body_size())
                            .font_weight(FontWeight::SEMIBOLD)
                            .whitespace_normal()
                            .debug_selector(|| "security.delete.name".to_owned())
                            .child(impact.identity.name.clone()),
                    )
                    .when(!detail.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(metrics.caption_size())
                                .whitespace_normal()
                                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                .font_family(crate::app::terminal::monospace_family())
                                .debug_selector(|| "security.delete.identity".to_owned())
                                .child(detail.clone()),
                        )
                    }),
            );
        let n = impact.affected.len();
        let g = impact.affected_groups.len();
        let warning = if n == 0 && g == 0 {
            strings.delete_none_affected
        } else if impact.affected.iter().any(|item| item.usage.indirect()) {
            strings.delete_indirect
        } else {
            strings.delete_warning
        };
        body = body.child(
            components::banner(Tone::Warning, metrics)
                .whitespace_normal()
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(warning),
        );
        if g > 0 {
            let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
            let headline = copy::fill(minimal.vault_used_by_groups, &[("count", &g.to_string())]);
            let names = impact
                .affected_groups
                .iter()
                .map(shellune_core::GroupPath::to_canonical)
                .collect::<Vec<_>>()
                .join(", ");
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .debug_selector(|| "security.delete.groups".to_owned())
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::swatch(palette::TEXT_PRIMARY))
                            .child(headline),
                    )
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .whitespace_normal()
                            .child(names),
                    ),
            );
        }
        if n > 0 {
            let affected = impact.affected.clone();
            let row_height = metrics.scale(CONNECTION_HEIGHT);
            let list = gpui::uniform_list("security.delete.entries", n, move |range, _, _| {
                range
                    .map(|i| {
                        let row = &affected[i];
                        let subtitle = if row.usage.indirect() {
                            format!("{} · {}", row.usage.label(strings), row.target)
                        } else {
                            row.target.clone()
                        };
                        div()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .min_w_0()
                            .w_full()
                            .h(row_height)
                            .id(("security.delete.row", i))
                            .tooltip(components::tooltip(format!("{}\n{}", row.name, subtitle)))
                            .pr(metrics.space(spacing::BASE))
                            .debug_selector(move || format!("security.delete.row.{i}"))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.label_size())
                                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                    .child(row.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(metrics.caption_size())
                                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                    .child(subtitle),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .size_full()
            .track_scroll(scroll.clone());
            body = body
                .child(
                    div()
                        .text_size(metrics.label_size())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(copy::fill(
                            strings.delete_affected,
                            &[("count", &n.to_string())],
                        )),
                )
                .child(
                    div()
                        .relative()
                        .flex()
                        .w_full()
                        .min_w_0()
                        .flex_none()
                        .h(row_height * n.min(VISIBLE_CONNECTIONS) as f32)
                        .overflow_hidden()
                        .debug_selector(|| "security.delete.connections".to_owned())
                        .child(list)
                        .child(crate::app::scrollbar::for_list(
                            "security.delete.scrollbar",
                            scroll,
                        )),
                );
        }
        (title, body)
    }
}
