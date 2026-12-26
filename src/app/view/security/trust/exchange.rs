//! Import is a review of a parsed snapshot, not an immediate change on
//! choosing a file. Only the displayed additions can reach either store.
use super::*;
use crate::app::nav::Destination;
use crate::app::view::settings::Item;
use shellune_storage::{KnownHostSkipKind, KnownHostsImportReport, KnownHostsPreview};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    New,
    Duplicate,
    Conflict,
    Skipped,
}

impl Section {
    const ALL: [Self; 4] = [Self::New, Self::Duplicate, Self::Conflict, Self::Skipped];

    fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Duplicate => "duplicate",
            Self::Conflict => "conflict",
            Self::Skipped => "skipped",
        }
    }

    fn count(self, data: &KnownHostsPreview) -> usize {
        match self {
            Self::New => data.new_indices.len(),
            Self::Duplicate => data.duplicate_indices.len(),
            Self::Conflict => data.report.conflicts.len(),
            Self::Skipped => data.report.parsed.skipped.len(),
        }
    }

    fn labels(self, strings: &SecurityStrings) -> (&'static str, &'static str) {
        match self {
            Self::New => (strings.trust_incoming, strings.trust_add_hint),
            Self::Duplicate => (strings.trust_existing, strings.trust_existing_hint),
            Self::Conflict => (strings.trust_conflicts, strings.trust_conflict_hint_import),
            Self::Skipped => (strings.trust_skipped, strings.trust_skipped_hint),
        }
    }
}

pub(crate) struct Import {
    path: PathBuf,
    preview: Arc<KnownHostsPreview>,
    section: Section,
    scroll: gpui::UniformListScrollHandle,
    refusal: Option<String>,
}

impl ShelluneView {
    fn trust_picker_current(&self, epoch: u64) -> bool {
        self.security.vault_epoch == epoch
            && !self.security.lock.locked
            && !self.trust_actions_busy()
            && self.workspace.destination() == Destination::Settings
            && self.settings_nav.shows_item(Item::HostTrust)
    }

    pub(super) fn security_choose_import_known_hosts(&mut self, cx: &mut Context<Self>) {
        let epoch = self.security.vault_epoch;
        if !self.trust_picker_current(epoch) {
            return;
        }
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(
                self.security_strings().trust_import_known_hosts,
            )),
        });
        cx.spawn(async move |this, cx| {
            let path = match answer.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.trust_file_error(false, error.to_string(), cx)
                    });
                    return;
                }
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let Ok(Some(trust)) = this.update(cx, |view, cx| {
                if !view.trust_picker_current(epoch) {
                    return None;
                }
                view.security.trust.reading = Some(epoch);
                view.security.notice = None;
                cx.notify();
                Some(view.effective_trust())
            }) else {
                return;
            };
            let (path, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = std::fs::read_to_string(&path)
                        .map(|text| trust.preview_openssh_known_hosts(&text, remote_now()));
                    (path, result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.security.trust.reading != Some(epoch) {
                    return;
                }
                view.security.trust.reading = None;
                cx.notify();
                if !view.trust_picker_current(epoch) {
                    return;
                }
                match result {
                    Ok(preview) => view.open_trust_import(path, preview, cx),
                    Err(error) => view.trust_file_error(false, error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    fn trust_file_error(&mut self, export: bool, error: String, cx: &mut Context<Self>) {
        let strings = self.security_strings();
        let label = if export {
            strings.trust_export_failed
        } else {
            strings.import_file_failed
        };
        self.security_set_notice(Tone::Danger, format!("{label} · {error}"), cx);
    }

    fn open_trust_import(
        &mut self,
        path: PathBuf,
        preview: KnownHostsPreview,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = Section::ALL
            .into_iter()
            .find(|section| section.count(&preview) > 0)
        else {
            self.security_set_notice(
                Tone::Warning,
                self.security_strings().trust_file_empty.to_owned(),
                cx,
            );
            return;
        };
        self.security
            .dialog_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.security.dialog = Some(SecurityDialog::KnownHosts(Import {
            path,
            preview: Arc::new(preview),
            section,
            scroll: gpui::UniformListScrollHandle::default(),
            refusal: None,
        }));
        cx.notify();
    }

    pub(in super::super) fn submit_trust_import(&mut self, cx: &mut Context<Self>) {
        let Some(SecurityDialog::KnownHosts(import)) = &self.security.dialog else {
            return;
        };
        let preview = import.preview.clone();
        if preview.additions.is_empty() {
            self.security_close_dialog(cx);
            return;
        }
        if let Err(error) = self.commit_trust_import(&preview, cx) {
            if let Some(SecurityDialog::KnownHosts(import)) = &mut self.security.dialog {
                import.refusal = Some(error);
            }
            cx.notify();
        }
    }

    fn commit_trust_import(
        &mut self,
        preview: &KnownHostsPreview,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let strings = self.security_strings();
        if self.security.lock.locked || self.security.busy() || self.security_gate_busy() {
            return Err(strings.lock_busy.to_owned());
        }
        if let Some(error) = &self.security.open_problem {
            return Err(format!("{} · {error}", strings.vault_failed));
        }
        if !self.sync_slot_busy() {
            let latest = self
                .trust
                .load()
                .map_err(|error| format!("{} · {error}", strings.trust_write_failed))?;
            if latest != self.trust_book {
                self.adopt_trust(Ok(latest));
            }
        }
        let report = &preview.report;
        if report.imported > 0 {
            // Check for a new local or vault entry even if it has the same
            // fingerprint. There must be no silent change in the reviewed set.
            let mut next = self.trust_book.clone();
            if self.security.content.as_ref().is_some_and(|content| {
                let mut vault = content.trust().clone();
                vault.merge_missing_from(&preview.additions) != report.imported
            }) || next.merge_missing_from(&preview.additions) != report.imported
            {
                return Err(strings.trust_import_changed.to_owned());
            }
            let previous = std::mem::replace(&mut self.trust_book, next);
            if let Err(error) = self.write_trust_file() {
                self.trust_book = previous;
                return Err(format!("{} · {error}", strings.trust_write_failed));
            }
            self.note_data_changed(cx);
            self.security.trust_sync_dirty = true;
        }
        if matches!(self.security.dialog, Some(SecurityDialog::KnownHosts(_))) {
            self.security_close_dialog(cx);
        }
        self.trust_import_summary(report, cx);
        if report.imported > 0 {
            self.security_reconcile_trust(cx);
        }
        Ok(())
    }

    fn trust_import_summary(&mut self, report: &KnownHostsImportReport, cx: &mut Context<Self>) {
        let tone = if !report.conflicts.is_empty() || !report.parsed.skipped.is_empty() {
            Tone::Warning
        } else {
            Tone::Positive
        };
        let summary = copy::fill(
            self.security_strings().trust_import_done,
            &[
                ("imported", &report.imported.to_string()),
                ("already", &report.already_trusted.to_string()),
                ("conflicts", &report.conflicts.len().to_string()),
                ("skipped", &report.parsed.skipped.len().to_string()),
            ],
        );
        self.security_set_notice(tone, summary, cx);
    }

    #[cfg(test)]
    pub(crate) fn security_import_known_hosts_from_text(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> KnownHostsImportReport {
        let preview = self
            .effective_trust()
            .preview_openssh_known_hosts(text, remote_now());
        self.commit_trust_import(&preview, cx)
            .expect("commit the reviewed host keys");
        preview.report
    }

    pub(super) fn security_choose_export_known_hosts(&mut self, cx: &mut Context<Self>) {
        let epoch = self.security.vault_epoch;
        if !self.trust_picker_current(epoch) {
            return;
        }
        let answer = cx.prompt_for_new_path(&default_ssh_directory(), Some("known_hosts"));
        cx.spawn(async move |this, cx| {
            let Ok(answer) = answer.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                if !view.trust_picker_current(epoch) {
                    return;
                }
                match answer {
                    Ok(Some(path)) => {
                        let _ = view.security_export_known_hosts_to(path, cx);
                    }
                    Ok(None) => {}
                    Err(error) => view.trust_file_error(true, error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn security_export_known_hosts_to(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let strings = self.security_strings();
        let trust = self.effective_trust();
        let count = trust.entries().len();
        let text = format_openssh_known_hosts(&trust);
        if let Err(error) = write_public_export(&path, text.as_bytes()) {
            self.trust_file_error(true, error.clone(), cx);
            return Err(error);
        }
        let summary = copy::fill(
            strings.trust_export_done,
            &[
                ("count", &count.to_string()),
                ("path", &path.display().to_string()),
            ],
        );
        self.security_set_notice(Tone::Positive, summary, cx);
        Ok(count)
    }

    pub(in super::super) fn trust_import_dialog(
        &self,
        import: &Import,
        cx: &mut Context<Self>,
    ) -> (String, Option<String>, Icon, Div, Div) {
        let strings = self.security_strings();
        let metrics = self.metrics();
        let data = import.preview.clone();
        let section = import.section;
        let count = section.count(&data);
        let added = data.new_indices.len();
        let mut tabs = components::segmented(metrics).w_full().flex_none();
        for target in Section::ALL {
            let n = target.count(&data);
            if n == 0 {
                continue;
            }
            let id = format!("security.trust.import.{}", target.name());
            let (label, _) = target.labels(strings);
            tabs = tabs.child(
                components::segment(format!("{label}  {n}"), section == target, metrics)
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || id.clone())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(SecurityDialog::KnownHosts(import)) = &mut view.security.dialog
                            && import.section != target
                        {
                            import.section = target;
                            import
                                .scroll
                                .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
                            cx.notify();
                        }
                    })),
            );
        }
        let height = metrics.scale(if section == Section::Conflict {
            CONFLICT_ROW
        } else {
            IMPORT_ROW
        });
        let list = gpui::uniform_list(
            ("trust.import", section as usize),
            count,
            move |range, _, _| {
                range
                    .map(|i| import_row(section, &data, i, strings, metrics).h(height))
                    .collect::<Vec<_>>()
            },
        )
        .size_full()
        .track_scroll(import.scroll.clone());
        let (_, hint) = section.labels(strings);
        let limit = if section == Section::Conflict { 3 } else { 4 };
        let body = self
            .security_dialog_body("security.dialog.known-hosts", cx)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .text_size(metrics.caption_size())
                    .id("trust.import.file")
                    .tooltip(components::tooltip(import.path.display().to_string()))
                    .child(
                        import
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    ),
            )
            .children(
                import
                    .refusal
                    .as_ref()
                    .map(|message| security_refusal_banner(message.clone(), metrics)),
            )
            .child(tabs)
            .child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(hint),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .w_full()
                    .min_w_0()
                    .h(height * count.min(limit) as f32)
                    .overflow_hidden()
                    .debug_selector(|| "security.trust.import.rows".to_owned())
                    .child(list)
                    .child(crate::app::scrollbar::for_list(
                        "trust.import.scroll",
                        &import.scroll,
                    )),
            );
        let footer = if added == 0 {
            components::modal_footer(metrics).child(
                self.text_button(
                    "security.dialog.submit".into(),
                    strings.close,
                    Variant::Primary,
                    cx,
                    |view, cx| view.security_close_dialog(cx),
                )
                .h(metrics.control_height()),
            )
        } else {
            self.security_dialog_footer(
                copy::fill(strings.trust_add_new, &[("count", &added.to_string())]),
                Variant::Primary,
                cx,
            )
        };
        (
            strings.trust_review_import.to_owned(),
            None,
            Icon::Import,
            body,
            footer,
        )
    }
}

const IMPORT_ROW: f32 = 64.;
const CONFLICT_ROW: f32 = 88.;

fn import_row(
    section: Section,
    data: &KnownHostsPreview,
    i: usize,
    strings: &'static SecurityStrings,
    metrics: Metrics,
) -> Div {
    let row = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .justify_center()
        .gap(metrics.space(spacing::HAIRLINE))
        .pr(metrics.space(spacing::SNUG))
        .border_t_1()
        .border_color(theme::swatch(palette::BORDER_SUBTLE))
        .text_size(metrics.caption_size())
        .text_color(theme::swatch(palette::TEXT_SECONDARY))
        .debug_selector(move || format!("security.trust.import.row.{i}"));
    let title = |line: usize, label: String, subtitle: &str| {
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::SNUG))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(metrics.medium_weight())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .id(("trust.import.label", i))
                    .tooltip(components::tooltip(label.clone()))
                    .child(label),
            )
            .child(div().min_w_0().truncate().child(subtitle.to_owned()))
            .child(div().flex_1())
            .child(div().flex_none().child(copy::fill(
                strings.trust_line,
                &[("line", &line.to_string())],
            )))
    };
    let value = |fp: &str, label: Option<&'static str>| {
        div()
            .flex()
            .w_full()
            .items_center()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                components::copy_on_click(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .font_family(crate::app::terminal::monospace_family()),
                    fp.to_owned(),
                )
                .child(fp.to_owned()),
            )
            .children(label)
    };
    match section {
        Section::New | Section::Duplicate => {
            let index = if section == Section::New {
                data.new_indices[i]
            } else {
                data.duplicate_indices[i]
            };
            let host = &data.report.parsed.entries[index];
            row.child(title(
                host.line,
                endpoint(&host.host, host.port),
                &host.key.algorithm,
            ))
            .child(value(&host.key.fingerprint, None))
        }
        Section::Conflict => {
            let conflict = &data.report.conflicts[i];
            row.child(title(
                conflict.line,
                endpoint(&conflict.host, conflict.port),
                &conflict.algorithm,
            ))
            .child(value(
                &conflict.existing_fingerprint,
                Some(strings.trust_keep),
            ))
            .child(value(
                &conflict.presented_fingerprint,
                Some(strings.trust_skip),
            ))
        }
        Section::Skipped => {
            let skip = &data.report.parsed.skipped[i];
            let (reason, detail) = match skip.kind {
                KnownHostSkipKind::Revoked => (
                    strings.trust_skip_revoked,
                    strings.trust_skip_revoked_detail,
                ),
                KnownHostSkipKind::CertAuthority => {
                    (strings.trust_skip_cert, strings.trust_skip_cert_detail)
                }
                KnownHostSkipKind::HashedHostname => {
                    (strings.trust_skip_hashed, strings.trust_skip_hashed_detail)
                }
                KnownHostSkipKind::PatternHostname => (
                    strings.trust_skip_pattern,
                    strings.trust_skip_pattern_detail,
                ),
                KnownHostSkipKind::Malformed => (
                    strings.trust_skip_invalid,
                    strings.trust_skip_invalid_detail,
                ),
            };
            row.child(title(skip.line, reason.to_owned(), "")).child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .id(("trust.skip.reason", i))
                    .tooltip(components::tooltip(detail))
                    .child(detail),
            )
        }
    }
}

#[cfg(any(test, feature = "ui-capture"))]
impl ShelluneView {
    pub(crate) fn preview_known_hosts_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let data = self
            .effective_trust()
            .preview_openssh_known_hosts(text, remote_now());
        self.open_trust_import("known_hosts".into(), data, cx);
    }
}

#[cfg(feature = "ui-capture")]
impl ShelluneView {
    pub(crate) fn capture_trust_import(
        &mut self,
        section: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        use base64::Engine as _;
        self.capture_trust_entries(5);
        let example = |byte: u8| {
            let bytes = [&b"\0\0\0\x0bssh-ed25519\0\0\0\x20"[..], &[byte; 32]].concat();
            format!(
                "ssh-ed25519 {}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        };
        let text = format!(
            "edge.example.com {a}\n[staging.example.org]:2202 {a}\n[2001:db8::1]:2222 {b}\nedge.example.com {a}\nweb-00.example.com {b}\nweb-02.example.com {a}\n@revoked old.example.net {c}\n*.example.net {a}\n|1|abc123=|def456= {a}\nincomplete",
            a = example(35),
            b = example(73),
            c = example(23)
        );
        self.preview_known_hosts_text(&text, cx);
        let Some(SecurityDialog::KnownHosts(import)) = &mut self.security.dialog else {
            return Err("missing trust review".to_owned());
        };
        import.section = Section::ALL
            .into_iter()
            .find(|candidate| candidate.name() == section && candidate.count(&import.preview) > 0)
            .ok_or_else(|| format!("missing import section {section}"))?;
        Ok(())
    }
}
