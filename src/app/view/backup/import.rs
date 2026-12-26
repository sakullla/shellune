//! Import preview and the fixed decision area. Keep destructive consequences
//! visible even when a backup contains many missing files or changed records.

use super::*;

impl ShelluneView {
    pub(super) fn import_dialog(
        &self,
        dialog: &ImportDialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let strings = self.backup_strings();
        let file = dialog.path.file_name().map_or_else(
            || dialog.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let (header, subtitle) = self.modal_header(
            Some(Icon::Import),
            strings.import_title.to_owned(),
            Some(file),
            "backup.import.close",
            cx,
            |this, cx| this.close_backup(cx),
        );
        let body = self.backup_body("backup.import.body", cx);
        let footer = self.backup_footer();
        let (body, footer) = match &dialog.stage {
            ImportStage::Refused(reason) => (
                body.child(self.backup_banner(
                    Tone::Danger,
                    strings.import_refused,
                    "backup.import.refused",
                ))
                .child(self.backup_caption(reason.clone(), "backup.import.reason")),
                footer.child(
                    self.backup_primary(
                        "backup.import.done",
                        strings.close,
                        Variant::Primary,
                        true,
                        cx,
                        |this, cx| this.close_backup(cx),
                    )
                    .track_focus(&dialog.controls.primary)
                    .focus(super::super::files_focus_ring),
                ),
            ),
            ImportStage::Locked {
                field,
                problem,
                running,
                ..
            } => {
                let running = *running;
                let mut body = body
                    .child(self.backup_caption(strings.import_locked, "backup.import.locked"))
                    .child(self.backup_field(
                        strings.passphrase,
                        "backup.import.passphrase",
                        field,
                    ));
                if let Some(problem) = problem {
                    body = body.child(self.backup_banner(
                        Tone::Danger,
                        problem.clone(),
                        "backup.import.problem",
                    ));
                }
                (
                    body,
                    footer
                        .child(
                            self.text_button(
                                SharedString::from("backup.import.cancel"),
                                strings.cancel,
                                Variant::Ghost,
                                cx,
                                |this, cx| this.close_backup(cx),
                            )
                            .track_focus(&dialog.controls.cancel)
                            .focus(super::super::files_focus_ring),
                        )
                        .child(
                            self.text_button(
                                SharedString::from("backup.import.skip"),
                                strings.import_skip_secrets,
                                Variant::Secondary,
                                cx,
                                |this, cx| this.skip_backup_secrets(cx),
                            )
                            .track_focus(&dialog.controls.choice)
                            .focus(super::super::files_focus_ring),
                        )
                        .child(
                            self.backup_primary(
                                "backup.import.unlock",
                                if running {
                                    strings.import_running
                                } else {
                                    strings.import_unlock
                                },
                                Variant::Primary,
                                !running,
                                cx,
                                |this, cx| this.unlock_backup(cx),
                            )
                            .track_focus(&dialog.controls.primary)
                            .focus(super::super::files_focus_ring),
                        ),
                )
            }
            ImportStage::VaultLocked {
                field,
                problem,
                running,
                ..
            } => {
                let running = *running;
                let mut body = body
                    .child(
                        self.backup_caption(
                            strings.import_vault_locked,
                            "backup.import.vault.locked",
                        ),
                    )
                    .child(self.backup_field(
                        strings.export_vault_passphrase,
                        "backup.import.vault.passphrase",
                        field,
                    ));
                if let Some(problem) = problem {
                    body = body.child(self.backup_banner(
                        Tone::Danger,
                        problem.clone(),
                        "backup.import.problem",
                    ));
                }
                (
                    body,
                    footer
                        .child(
                            self.text_button(
                                SharedString::from("backup.import.cancel"),
                                strings.cancel,
                                Variant::Ghost,
                                cx,
                                |this, cx| this.close_backup(cx),
                            )
                            .track_focus(&dialog.controls.cancel)
                            .focus(super::super::files_focus_ring),
                        )
                        .child(
                            self.backup_primary(
                                "backup.import.vault.unlock",
                                if running {
                                    strings.import_running
                                } else {
                                    strings.import_unlock
                                },
                                Variant::Primary,
                                !running,
                                cx,
                                |this, cx| this.unlock_backup_vault(cx),
                            )
                            .track_focus(&dialog.controls.primary)
                            .focus(super::super::files_focus_ring),
                        ),
                )
            }
            ImportStage::Applying => (
                body.child(self.backup_caption(strings.import_running, "backup.import.working")),
                footer,
            ),
            ImportStage::Preview(preview) => {
                self.import_preview(preview, &dialog.controls, body, footer, cx)
            }
            ImportStage::Applied {
                snapshot,
                changed,
                saved,
                vault,
                not_forgotten,
            } => {
                let mut text = match (snapshot, changed) {
                    (Some(path), true) => copy::fill(
                        strings.import_done_body,
                        &[(
                            "path",
                            &super::super::home_relative(&path.display().to_string()),
                        )],
                    ),
                    _ => strings.import_done_nothing.to_owned(),
                };
                if *saved > 0 {
                    text.push(' ');
                    text.push_str(&copy::fill(
                        strings.import_done_secrets,
                        &[("count", &saved.to_string())],
                    ));
                }
                if *vault {
                    text.push(' ');
                    text.push_str(strings.import_done_vault);
                }
                let mut body =
                    body.child(self.backup_banner(Tone::Positive, text, "backup.import.applied"));
                if !not_forgotten.is_empty() {
                    body = body.child(self.backup_list(
                        Tone::Warning,
                        "backup.import.not-forgotten",
                        strings.import_not_forgotten.to_owned(),
                        not_forgotten.clone(),
                    ));
                }
                (
                    body,
                    footer.child(
                        self.backup_primary(
                            "backup.import.done",
                            strings.close,
                            Variant::Primary,
                            true,
                            cx,
                            |this, cx| this.close_backup(cx),
                        )
                        .track_focus(&dialog.controls.primary)
                        .focus(super::super::files_focus_ring),
                    ),
                )
            }
        };
        self.modal_with(
            window,
            "backup.import.dialog",
            if matches!(dialog.stage, ImportStage::Preview(_)) {
                640.0
            } else {
                560.0
            },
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

    /// A notice with an introduction and one line per item.
    fn backup_list(
        &self,
        tone: Tone,
        selector: &'static str,
        intro: String,
        lines: Vec<String>,
    ) -> Div {
        let metrics = self.metrics();
        let mut list = components::banner(tone, metrics)
            .debug_selector(move || selector.to_owned())
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::HAIRLINE))
            .whitespace_normal()
            .text_color(theme::swatch(palette::TEXT_PRIMARY))
            .child(SharedString::from(intro));
        for line in lines {
            list = list.child(
                div()
                    .text_size(metrics.caption_size())
                    .child(SharedString::from(line)),
            );
        }
        list
    }

    /// One line of the preview: what kind of record, and what happens to it.
    fn backup_count_row(
        &self,
        id: &'static str,
        label: &'static str,
        value: String,
        removal: bool,
    ) -> Div {
        let metrics = self.metrics();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::BASE))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER_SUBTLE))
            .debug_selector(move || format!("backup.count.{id}"))
            .child(
                div()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(label),
            )
            .child(
                div()
                    .text_size(metrics.label_size())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if removal {
                        Tone::Danger.text()
                    } else {
                        theme::swatch(palette::TEXT_PRIMARY)
                    })
                    .child(SharedString::from(value)),
            )
    }

    fn change_text(&self, change: Change) -> String {
        let strings = self.backup_strings();
        if change.is_empty() {
            return strings.preview_unchanged.to_owned();
        }
        copy::fill(
            strings.preview_change,
            &[
                ("added", &change.added.to_string()),
                ("updated", &change.updated.to_string()),
                ("removed", &change.removed.to_string()),
            ],
        )
    }

    fn import_preview(
        &self,
        preview: &BackupPreview,
        controls: &Controls,
        body: Div,
        footer: Div,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let strings = self.backup_strings();
        let plan = &preview.plan;
        let document = &preview.document;
        let source = copy::fill(
            strings.import_source,
            &[
                ("platform", &platform_label(document.source_platform())),
                ("version", document.source_app_version()),
                (
                    "date",
                    &crate::app::hosts::format_unix(document.created_unix()),
                ),
            ],
        );
        let mut secrets = match preview.secrets {
            Secrets::NotInFile => strings.preview_secrets_none.to_owned(),
            Secrets::Skipped => strings.preview_secrets_skipped.to_owned(),
            Secrets::Opened(_) => copy::fill(
                strings.preview_secrets_count,
                &[("count", &plan.secrets_to_import().to_string())],
            ),
        };
        let forgets = plan.secrets_to_forget();
        if !forgets.is_empty() {
            secrets.push_str(" \u{b7} ");
            secrets.push_str(&copy::fill(
                strings.preview_secrets_forget,
                &[("count", &forgets.len().to_string())],
            ));
        }
        // The vault part of a version 2 backup is restored as one piece with
        // the document; the preview says what it holds and that it replaces
        // this device's vault, which is the decision the confirm makes (R9).
        let vault_line = preview.vault.as_ref().map(|vault| {
            copy::fill(
                strings.preview_vault_line,
                &[
                    ("keys", &vault.content.keys().count().to_string()),
                    (
                        "passwords",
                        &vault.content.credentials().count().to_string(),
                    ),
                    ("trust", &vault.content.trust().entries().len().to_string()),
                ],
            )
        });
        let metrics = self.metrics();
        let mut counts = components::settings_surface_card(metrics)
            .p(px(0.0))
            .gap(px(0.0))
            .overflow_hidden()
            .debug_selector(|| "backup.import.counts".to_owned());
        let mut unchanged = Vec::new();
        for (id, label, change) in [
            ("hosts", strings.preview_hosts, plan.hosts()),
            ("groups", strings.preview_groups, plan.groups()),
            ("forwards", strings.preview_forwards, plan.forwards()),
            ("snippets", strings.preview_snippets, plan.snippets()),
            ("notes", strings.preview_notes, plan.notes()),
            (
                "ai-providers",
                strings.preview_ai_providers,
                plan.ai_providers(),
            ),
            (
                "known-hosts",
                strings.preview_known_hosts,
                plan.known_hosts(),
            ),
        ] {
            if change.is_empty() {
                unchanged.push((id, label));
            } else {
                counts = counts.child(self.backup_count_row(
                    id,
                    label,
                    self.change_text(change),
                    change.removed > 0,
                ));
            }
        }
        if plan.preferences_changed() || plan.keymap_changed() {
            let hint = if plan.keymap_changed() {
                strings.preview_keymap_changed
            } else {
                strings.preview_preferences_changed
            };
            counts = counts.child(self.backup_count_row(
                "preferences",
                strings.preview_preferences,
                hint.into(),
                false,
            ));
        } else {
            unchanged.push(("preferences", strings.preview_preferences));
        }
        if let Some(vault_line) = vault_line {
            counts = counts.child(self.backup_count_row(
                "vault",
                strings.preview_vault,
                vault_line,
                false,
            ));
        }
        if preview.vault.is_none() || !forgets.is_empty() {
            counts = counts.child(self.backup_count_row(
                "secrets",
                strings.preview_secrets,
                secrets,
                !forgets.is_empty(),
            ));
        }
        if !unchanged.is_empty() {
            let mut summary = div()
                .flex()
                .flex_wrap()
                .items_center()
                .min_w_0()
                .gap(metrics.space(spacing::TIGHT))
                .px(metrics.space(spacing::BASE))
                .py(metrics.space(spacing::SNUG))
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "backup.import.unchanged".to_owned())
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(strings.preview_unchanged),
                );
            for (index, (id, label)) in unchanged.into_iter().enumerate() {
                summary = summary.when(index > 0, |row| row.child("·")).child(
                    div()
                        .whitespace_nowrap()
                        .debug_selector(move || format!("backup.count.{id}"))
                        .child(label),
                );
            }
            counts = counts.child(summary);
        }

        let mut body = body.child(self.backup_caption(source, "backup.import.source"));
        if let Some(problem) = &preview.problem {
            body = body.child(self.backup_banner(
                Tone::Danger,
                problem.clone(),
                "backup.import.problem",
            ));
        }
        body = body.child(counts);
        if !preview.ai_secrets_to_forget.is_empty() {
            body = body.child(self.backup_banner(
                Tone::Warning,
                copy::fill(
                    strings.preview_ai_forget,
                    &[("count", &preview.ai_secrets_to_forget.len().to_string())],
                ),
                "backup.import.forget.ai",
            ));
        }
        if !forgets.is_empty() {
            body = body.child(self.backup_list(
                Tone::Warning,
                "backup.import.forget",
                strings.preview_forget_names.to_owned(),
                forgets.iter().map(|id| preview.name_of(*id)).collect(),
            ));
        }
        if !plan.trust_conflicts().is_empty() {
            body = body.child(
                self.backup_list(
                    Tone::Warning,
                    "backup.import.trust",
                    copy::fill(
                        strings.preview_trust_conflicts,
                        &[("count", &plan.trust_conflicts().len().to_string())],
                    ),
                    plan.trust_conflicts()
                        .iter()
                        .map(|conflict| {
                            copy::fill(
                                strings.preview_trust_line,
                                &[
                                    (
                                        "server",
                                        &format!(
                                            "{}:{} ({})",
                                            conflict.host, conflict.port, conflict.algorithm
                                        ),
                                    ),
                                    ("local", &short_fingerprint(&conflict.local_fingerprint)),
                                    ("file", &short_fingerprint(&conflict.document_fingerprint)),
                                ],
                            )
                        })
                        .collect(),
                ),
            );
        }
        // The values that came from another kind of machine and are not already named
        // below as a key that is missing here: a key path that exists, a serial device.
        let named: HashSet<HostId> = preview.missing_keys.iter().map(|key| key.id).collect();
        let fallbacks: Vec<String> = plan
            .fallbacks()
            .iter()
            .filter(|fallback| {
                !(fallback.field == PlatformField::IdentityFile && named.contains(&fallback.id))
            })
            .map(|fallback| format!("{} \u{2014} {}", fallback.name, fallback.value))
            .collect();
        if !fallbacks.is_empty() {
            body = body.child(self.backup_list(
                Tone::Neutral,
                "backup.import.fallbacks",
                copy::fill(
                    strings.preview_fallbacks,
                    &[("platform", &platform_label(document.source_platform()))],
                ),
                fallbacks,
            ));
        }
        if !preview.missing_keys.is_empty() {
            let metrics = self.metrics();
            let source = platform_label(document.source_platform());
            let mut list = components::banner(Tone::Warning, metrics)
                .debug_selector(|| "backup.import.keys".to_owned())
                .flex()
                .flex_col()
                .gap(metrics.scale(spacing::HAIRLINE))
                .whitespace_normal()
                .text_color(theme::swatch(palette::TEXT_PRIMARY))
                .child(strings.preview_missing_keys);
            for key in &preview.missing_keys {
                let mut line = format!("{} \u{2014} {}", key.name, key.path);
                if key.foreign {
                    line.push_str(&format!(
                        " ({})",
                        copy::fill(strings.preview_key_from, &[("platform", &source)])
                    ));
                }
                list = list.child(
                    div()
                        .text_size(metrics.caption_size())
                        .child(SharedString::from(line)),
                );
            }
            body = body.child(list);
        }
        let mode = preview.mode;
        if plan.is_empty() && preview.vault.is_none() && preview.ai_secrets_to_forget.is_empty() {
            body = body.child(self.backup_banner(
                Tone::Neutral,
                strings.preview_nothing,
                "backup.import.nothing",
            ));
        }
        let mut choice = components::segmented(metrics)
            .flex_none()
            .flex_nowrap()
            .id("backup.mode.control")
            .debug_selector(|| "backup.mode".to_owned())
            .track_focus(&controls.choice)
            .focus(super::super::files_focus_ring);
        for (id, label, option) in [
            ("backup.mode.0", strings.mode_merge, ApplyMode::Merge),
            ("backup.mode.1", strings.mode_replace, ApplyMode::Replace),
        ] {
            choice = choice.child(
                components::segment(label, option == mode, metrics)
                    .min_w(components::segment_reserved_width(label, metrics))
                    .justify_center()
                    .whitespace_nowrap()
                    .id(id)
                    .debug_selector(move || id.to_owned())
                    .on_click(cx.listener(move |view, _, _, cx| view.set_backup_mode(option, cx))),
            );
        }
        let mut footer = footer
            .flex_col()
            .flex_nowrap()
            .items_start()
            .gap(metrics.space(spacing::SNUG))
            .debug_selector(|| "backup.import.decisions".to_owned());
        if preview.vault.is_some() {
            footer = footer.child(self.backup_banner(
                Tone::Warning,
                strings.preview_vault_replace,
                "backup.import.vault.note",
            ));
        }
        if preview.confirm_replace {
            footer = footer.child(self.backup_banner(
                Tone::Danger,
                strings.replace_confirm,
                "backup.import.confirm",
            ));
        } else {
            footer = footer.child(self.backup_caption(
                match mode {
                    ApplyMode::Merge => strings.mode_merge_hint,
                    ApplyMode::Replace => strings.mode_replace_hint,
                },
                "backup.mode.hint",
            ));
        }
        let (label, variant) = match (mode, preview.confirm_replace) {
            (ApplyMode::Merge, _) => (strings.apply_merge, Variant::Primary),
            (ApplyMode::Replace, false) => (strings.apply_replace, Variant::Danger),
            (ApplyMode::Replace, true) => (strings.apply_replace_confirm, Variant::Danger),
        };
        let footer = footer.child(
            div()
                .flex()
                .w_full()
                .items_center()
                .gap(metrics.space(spacing::TIGHT))
                .child(components::form_label(strings.mode_label, metrics))
                .child(choice)
                .child(div().flex_1())
                .child(
                    self.text_button(
                        SharedString::from("backup.import.cancel"),
                        strings.cancel,
                        Variant::Ghost,
                        cx,
                        |this, cx| this.close_backup(cx),
                    )
                    .track_focus(&controls.cancel)
                    .focus(super::super::files_focus_ring),
                )
                .child(
                    components::compact_button(label, variant, metrics)
                        .id(if preview.confirm_replace {
                            "backup.import.confirm-replace"
                        } else {
                            "backup.import.apply"
                        })
                        .debug_selector(|| "backup.import.apply".to_owned())
                        .track_focus(&controls.primary)
                        .focus(super::super::files_focus_ring)
                        .on_click(cx.listener(|view, event: &gpui::ClickEvent, _, cx| {
                            if event.click_count() == 1 {
                                view.apply_backup(cx);
                            }
                        })),
                ),
        );
        (body, footer)
    }
}
