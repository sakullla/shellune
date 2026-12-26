//! Export scope, passphrase entry and the result of the completed export.
use super::*;

impl ShelluneView {
    pub(super) fn export_dialog(
        &self,
        dialog: &ExportDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let strings = self.backup_strings();
        let done = dialog.report.is_some();
        let (header, subtitle) = self.modal_header(
            Some(if done { Icon::Check } else { Icon::Transfer }),
            strings.export_title.to_owned(),
            (!done).then(|| strings.export_intro.to_owned()),
            "backup.export.close",
            cx,
            |this, cx| this.close_backup(cx),
        );
        let metrics = self.metrics();
        let refusal = self.export_refusal(dialog, cx);
        let mut options = components::segmented(metrics)
            .w_full()
            .flex_nowrap()
            .flex_none()
            .debug_selector(|| "backup.export.contents".to_owned());
        let busy = dialog.choosing || dialog.running;
        for contents in Contents::ALL {
            let label = match contents {
                Contents::Data => strings.export_data_only,
                Contents::Passwords => strings.export_include_secrets,
                Contents::Vault => strings.export_include_vault,
            };
            let selected = contents == dialog.contents;
            let id = contents.selector();
            let option = components::segment(label, selected, metrics)
                .id(id)
                .debug_selector(move || id.to_owned())
                .flex_1()
                .justify_center()
                .whitespace_nowrap()
                .min_w_0()
                .when(selected, |el| {
                    el.track_focus(&dialog.controls.choice)
                        .focus(super::super::files_focus_ring)
                })
                .when(busy, |el| el.opacity(0.65).cursor_default())
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |view, _, _, cx| {
                        view.select_export_contents(contents, cx);
                    }))
                });
            options = options.child(option);
        }
        let mut body = self.backup_body("backup.export.body", cx).child(options);
        if dialog.contents == Contents::Vault {
            body = body
                .child(self.backup_caption(strings.export_vault_hint, "backup.export.vault.hint"));
            if self.saved_sync_passphrase().is_some() {
                body = body.child(
                    self.backup_caption(strings.export_vault_saved, "backup.export.vault.saved"),
                );
            } else {
                body = body
                    .child(self.backup_field(
                        strings.export_vault_passphrase,
                        "backup.export.vault.passphrase",
                        &dialog.vault_passphrase,
                    ))
                    .child(self.backup_field(
                        strings.export_vault_confirm,
                        "backup.export.vault.confirm",
                        &dialog.vault_confirm,
                    ));
            }
        }
        if dialog.contents == Contents::Passwords {
            body = body
                .child(
                    self.backup_caption(strings.export_secrets_hint, "backup.export.secrets.hint"),
                )
                .child(self.backup_field(
                    strings.passphrase,
                    "backup.export.passphrase",
                    &dialog.passphrase,
                ))
                .child(self.backup_field(
                    strings.passphrase_confirm,
                    "backup.export.confirm",
                    &dialog.confirm,
                ));
        } else if dialog.contents != Contents::Vault {
            body =
                body.child(self.backup_caption(strings.export_no_secrets, "backup.export.plain"));
        }
        if !busy && let Some(refusal) = refusal {
            body = body.child(self.backup_banner(Tone::Warning, refusal, "backup.export.refusal"));
        }
        if let Some(failure) = &dialog.failure {
            body = body.child(self.backup_banner(
                Tone::Danger,
                failure.clone(),
                "backup.export.failure",
            ));
        }
        let footer = if let Some(report) = &dialog.report {
            body = self
                .backup_body("backup.export.body", cx)
                .child(self.export_report(report));
            self.backup_footer().child(
                self.text_button(
                    "backup.export.cancel".into(),
                    strings.close,
                    Variant::Primary,
                    cx,
                    |view, cx| view.close_backup(cx),
                )
                .track_focus(&dialog.controls.primary)
                .focus(super::super::files_focus_ring),
            )
        } else {
            self.backup_footer()
                .child(
                    self.text_button(
                        "backup.export.cancel".into(),
                        strings.cancel,
                        Variant::Ghost,
                        cx,
                        |view, cx| view.close_backup(cx),
                    )
                    .track_focus(&dialog.controls.cancel)
                    .focus(super::super::files_focus_ring),
                )
                .child(
                    self.backup_primary(
                        "backup.export.save",
                        if dialog.running {
                            strings.export_running
                        } else {
                            strings.export_choose
                        },
                        Variant::Primary,
                        refusal.is_none() && !busy,
                        cx,
                        |this, cx| this.choose_backup_export_path(cx),
                    )
                    .track_focus(&dialog.controls.primary)
                    .focus(super::super::files_focus_ring),
                )
        };
        self.modal_with(
            window,
            "backup.export.dialog",
            560.0,
            ModalContent {
                header,
                subtitle,
                body: body.into_any_element(),
                footer: Some(footer),
            },
            ModalBehaviour {
                scroll: Some(dialog.controls.scroll.clone()),
                ..Default::default()
            },
        )
        .capture_key_down(cx.listener(Self::backup_key))
    }

    /// What an export wrote, and the passwords it could not take along.
    fn export_report(&self, report: &ExportReport) -> Div {
        let strings = self.backup_strings();
        let metrics = self.metrics();
        let path = super::super::home_relative(&report.path.display().to_string());
        let secrets = match report.secrets {
            Some(count) => Some(copy::fill(
                strings.export_done_secrets,
                &[("count", &count.to_string())],
            )),
            None if !report.vault => Some(strings.export_done_no_secrets.to_owned()),
            None => None,
        };
        let mut card = components::banner(Tone::Positive, metrics)
            .debug_selector(|| "backup.export.report".to_owned())
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .whitespace_normal()
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(strings.export_done),
            )
            .when(report.vault, |card| {
                card.child(
                    div()
                        .debug_selector(|| "backup.export.report.vault".to_owned())
                        .child(strings.export_done_vault),
                )
            })
            .child(
                div()
                    .debug_selector(|| "backup.export.report.path".to_owned())
                    .child(SharedString::from(copy::fill(
                        strings.export_done_path,
                        &[("path", &path)],
                    ))),
            )
            .when_some(secrets, |card, secrets| {
                card.child(SharedString::from(secrets))
            });
        for (names, intro, selector) in [
            (
                &report.unreadable,
                strings.export_unreadable,
                "backup.export.unreadable",
            ),
            (
                &report.missing,
                strings.export_missing,
                "backup.export.missing",
            ),
        ] {
            if names.is_empty() {
                continue;
            }
            card = card.child(
                div()
                    .debug_selector(move || selector.to_owned())
                    .text_color(Tone::Warning.text())
                    .child(SharedString::from(format!("{intro} {}", names.join(", ")))),
            );
        }
        card
    }
}
