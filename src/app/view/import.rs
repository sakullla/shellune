//! Importing the saved sessions of other clients (R4).
//!
//! The import dialog reads one source at a time: an SSH configuration (the original
//! importer, imported as a whole) or the sessions PuTTY, Xshell, MobaXterm or
//! SecureCRT saved, or a CSV file. The sessions of a client are shown as a review: one
//! row per session with a checkbox, every importable row chosen except the ones that
//! repeat a saved connection (by name, or by address, port and user) or an earlier row.
//! The import button counts the chosen rows, and nothing else is written.
//!
//! Whatever the source, the hosts, the groups and the forwarding rules an import adds
//! are written as one change through [`ImportTransaction`]: when a write fails, every
//! file already written is put back and the preview stays, so the same rows can be
//! imported again. Passwords are never imported; a row whose connection will have no
//! way to sign in says "Credential missing" before it is imported.

use gpui::prelude::*;
use gpui::{Context, Div, SharedString, div};
use shellune_storage::{
    Duplicate, ImportClient, ImportReview, ImportTransaction, ReviewRow, SourcePreview,
    TransactionError,
};

use super::{IMPORT_LINE_GAP, ShelluneView, caption_line};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::hosts::{
    IMPORT_ROW_LIMIT, ImportSource, client_import_message, import_credential_missing,
};
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::workspace::SectionStatus;

/// How many skipped sessions the review names before it only counts the rest.
const SKIPPED_SHOWN: usize = 12;

/// The narrowest the review's search field gets before the row wraps its buttons
/// under it, in logical pixels before zoom.
const SEARCH_MIN_WIDTH: f32 = 160.0;

impl ShelluneView {
    /// The placeholder of the import's path field, for the panel's source.
    pub(super) fn import_path_placeholder(&self) -> &'static str {
        let words = copy::import_for(self.workspace.locale());
        match self.import.source() {
            ImportSource::SshConfig => self.strings().import_path_placeholder,
            ImportSource::Client(ImportClient::Putty) => {
                if ImportSource::Client(ImportClient::Putty).reads_registry_when_empty() {
                    words.placeholder_putty_registry
                } else {
                    words.placeholder_putty
                }
            }
            ImportSource::Client(ImportClient::Xshell) => words.placeholder_xshell,
            ImportSource::Client(ImportClient::MobaXterm) => words.placeholder_mobaxterm,
            ImportSource::Client(ImportClient::SecureCrt) => words.placeholder_securecrt,
            ImportSource::Client(ImportClient::Csv) => words.placeholder_csv,
        }
    }

    /// The placeholder of the import's search field, for the panel's source.
    pub(super) fn import_search_placeholder(&self) -> &'static str {
        match self.import.source() {
            ImportSource::SshConfig => {
                copy::ux_for(self.workspace.locale()).import_search_placeholder
            }
            ImportSource::Client(_) => copy::import_for(self.workspace.locale()).search_placeholder,
        }
    }

    /// The path a source starts with: the file this platform's ssh reads, and nothing
    /// for a client (whose files live wherever its export was saved).
    fn import_default_path(source: ImportSource) -> String {
        match source {
            ImportSource::SshConfig => match shellune_storage::default_config_path() {
                Some(path) => path.display().to_string(),
                None => shellune_storage::DEFAULT_CONFIG_TEXT.to_owned(),
            },
            ImportSource::Client(_) => String::new(),
        }
    }

    /// Opens the import dialog on the sources of other clients (R4): the first start's
    /// "Import from other clients". An open dialog switches to them instead.
    pub(super) fn open_client_import(&mut self, cx: &mut Context<Self>) {
        let source = ImportSource::Client(ImportClient::Putty);
        if self.import.is_open() {
            if self.import.source() == ImportSource::SshConfig {
                self.select_import_source(source, cx);
            }
            return;
        }
        self.open_import_on(source, Self::import_default_path(source), cx);
    }

    /// Switches the open dialog to another source, dropping what the last one showed.
    pub(super) fn select_import_source(&mut self, source: ImportSource, cx: &mut Context<Self>) {
        if !self
            .import
            .set_source(source, Self::import_default_path(source))
        {
            return;
        }
        self.rebuild_import_path_field(cx);
        let placeholder = self.import_search_placeholder();
        if let Some(search) = self.import_search.clone() {
            search.update(cx, |field, cx| {
                field.set_text(String::new(), cx);
                field.set_placeholder(placeholder, cx);
            });
        }
        cx.notify();
    }

    /// Reads another client's sessions from the path in the dialog and lays them over
    /// the saved connections. A source that cannot be read shows the client, the file
    /// and the line, and offers nothing.
    pub(super) fn preview_client_import(&mut self, client: ImportClient, cx: &mut Context<Self>) {
        let path = self.import.path().trim().to_owned();
        let read = if path.is_empty() {
            // PuTTY keeps its sessions in the registry; an empty path reads them there.
            // The tests never read the machine's own registry.
            if self.import.source().reads_registry_when_empty() && cfg!(not(test)) {
                shellune_storage::import::putty::from_registry()
            } else {
                self.import
                    .set_error(copy::import_for(self.workspace.locale()).path_required);
                cx.notify();
                return;
            }
        } else {
            SourcePreview::read(client, &path)
        };
        match read {
            Ok(preview) => {
                let review = ImportReview::new(preview, &self.book);
                self.import.set_review(review);
            }
            Err(error) => self.import.set_error(error.to_string()),
        }
        cx.notify();
    }

    /// A transaction over the documents the window holds: what an import plans is
    /// planned against them, and what it writes is them plus the import.
    pub(super) fn import_transaction(&self) -> ImportTransaction {
        ImportTransaction::over(
            self.store.root(),
            self.book.clone(),
            self.groups.clone(),
            self.forwards.book().clone(),
        )
    }

    /// Writes an import's documents as one change, or holds them back while another
    /// writer runs, and shows what was saved.
    ///
    /// Refused - nothing written - while a data file could not be read (R7). A failed
    /// write puts back every file written before it; the reason says so.
    pub(super) fn commit_import(
        &mut self,
        transaction: ImportTransaction,
        hosts_changed: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(reason) = self.data_write_refusal() {
            return Err(reason);
        }
        let groups_changed = *transaction.groups() != self.groups;
        let forwards_changed = transaction.forwards() != self.forwards.book();
        let held = self.hold_import_documents(hosts_changed, groups_changed, forwards_changed);
        let (hosts, groups, forwards) = if held {
            (
                transaction.hosts().clone(),
                transaction.groups().clone(),
                transaction.forwards().clone(),
            )
        } else {
            match transaction.commit() {
                Ok(outcome) => (outcome.hosts, outcome.groups, outcome.forwards),
                Err(error) => return Err(self.import_failure_text(&error)),
            }
        };
        if !hosts_changed && !groups_changed && !forwards_changed {
            return Ok(());
        }
        self.book = hosts;
        self.key_presence.forget();
        if groups_changed {
            self.groups = groups;
        }
        if forwards_changed {
            if held {
                self.forwards.adopt(forwards);
            } else {
                self.forwards.replace_book(forwards);
            }
            self.sync_forward_section();
        }
        self.note_data_changed(cx);
        let items = self.book.hosts().to_vec();
        self.workspace.replace_hosts(SectionStatus::Ready, items);
        self.recheck_open_hosts();
        self.hosts.retain_selected(&self.book);
        Ok(())
    }

    /// Why an import transaction wrote nothing (or could not put everything back).
    fn import_failure_text(&self, error: &TransactionError) -> String {
        match error {
            TransactionError::Write {
                restored: false, ..
            } => error.to_string(),
            _ => copy::fill(
                copy::import_for(self.workspace.locale()).rolled_back,
                &[("reason", &error.to_string())],
            ),
        }
    }

    /// Imports the chosen rows of another client's sessions.
    pub(super) fn apply_client_import(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.import.source().client() else {
            return;
        };
        let Some(review) = self.import.review().cloned() else {
            return;
        };
        // A file that could not be read is not overwritten by an import planned
        // against the empty stand-in for it (R7): the review stays, with why.
        if let Some(reason) = self.data_write_refusal() {
            self.import.set_apply_error(reason);
            cx.notify();
            return;
        }
        let plan = review.plan(&self.book, &self.groups);
        if plan.is_empty() && plan.skipped().is_empty() {
            return;
        }
        let credentials = review
            .rows()
            .iter()
            .filter(|row| row.is_selected())
            .filter(|row| {
                !plan.skipped().iter().any(|skipped| {
                    skipped.name() == row.candidate().name()
                        && skipped.origin() == row.candidate().origin()
                })
            })
            .filter(|row| {
                import_credential_missing(row.candidate(), &|path| self.key_presence.missing(path))
            })
            .count();
        let mut transaction = self.import_transaction();
        let imported = match transaction.apply_client_plan(&plan) {
            Ok(imported) => imported,
            Err(error) => {
                self.import.set_apply_error(error.to_string());
                cx.notify();
                return;
            }
        };
        match self.commit_import(transaction, imported > 0, cx) {
            Ok(()) => {
                let (message, failed) = client_import_message(
                    copy::import_for(self.workspace.locale()),
                    client,
                    imported,
                    plan.renamed().len(),
                    credentials,
                    plan.skipped(),
                );
                self.hosts.set_message(message, failed);
                self.finish_import(cx);
            }
            // Nothing changed on disk, so the review stays with the same rows chosen.
            Err(reason) => self.import.set_apply_error(reason),
        }
        cx.notify();
    }

    /// Chooses or leaves out one row of the review.
    fn toggle_import_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.import.toggle_row(row);
        cx.notify();
    }

    /// The row of sources at the top of the dialog.
    pub(super) fn import_source_chooser(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let words = copy::import_for(self.workspace.locale());
        let current = self.import.source();
        let mut track = components::segmented(metrics);
        for source in ImportSource::ALL {
            let label: SharedString = match source {
                ImportSource::SshConfig => words.source_ssh.into(),
                ImportSource::Client(client) => client.label().into(),
            };
            let selector = format!("hosts.import.source.{}", source.key());
            let id = SharedString::from(selector.clone());
            track = track.child(
                components::segment(label, source == current, metrics)
                    .id(id)
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.select_import_source(source, cx);
                    })),
            );
        }
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .debug_selector(|| "hosts.import.sources".to_owned())
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(words.source_label),
            )
            .child(track)
    }

    /// What the dialog shows for another client, under the path row.
    pub(super) fn client_import_body(&self, mut card: Div, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::import_for(self.workspace.locale());

        if self.import.source() == ImportSource::Client(ImportClient::Csv) {
            let columns: Vec<&str> = shellune_storage::import::csv::CSV_COLUMNS
                .iter()
                .map(|(name, _)| *name)
                .collect();
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .w_full()
                    .debug_selector(|| "hosts.import.csv".to_owned())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(copy::fill(
                                words.csv_columns,
                                &[("columns", &columns.join(", "))],
                            ))),
                    )
                    .child(self.text_button(
                        SharedString::from("hosts.import.csv.template"),
                        words.csv_template,
                        Variant::Ghost,
                        cx,
                        |view, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                shellune_storage::import::csv::CSV_TEMPLATE.to_owned(),
                            ));
                            let title =
                                copy::import_for(view.workspace.locale()).csv_template_copied;
                            view.toast(Tone::Positive, title, None, cx);
                        },
                    )),
            );
        }

        if let Some(error) = self.import.error() {
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.scale(IMPORT_LINE_GAP))
                    .debug_selector(|| "hosts.import.error".to_owned())
                    .child(
                        div()
                            .text_size(metrics.label_size())
                            .text_color(Tone::Danger.text())
                            .child(strings.import_error_title),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(error.to_owned())),
                    ),
            );
            if !self.import.keeps_preview() {
                return card;
            }
        }

        let Some(review) = self.import.review() else {
            return card;
        };
        let preview = review.preview();

        card = card.child(
            div()
                .flex()
                .items_center()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(|| "hosts.import.source".to_owned())
                .child(
                    div()
                        .flex_none()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_MUTED))
                        .child(strings.import_source_label),
                )
                .child(
                    div()
                        .truncate()
                        .min_w_0()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                        .child(SharedString::from(preview.origin().to_owned())),
                ),
        );

        // What the source holds, before anything is chosen: the counts, the sessions
        // of a kind that is not imported, and the settings that do not come along.
        let blocked = review
            .rows()
            .iter()
            .filter(|row| !row.is_selectable())
            .count();
        let counts = copy::fill(
            words.counts,
            &[
                ("chosen", &review.selected_count().to_string()),
                ("duplicates", &review.duplicate_count().to_string()),
                ("blocked", &blocked.to_string()),
            ],
        );
        let mut summary = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(IMPORT_LINE_GAP))
            .w_full()
            .debug_selector(|| "hosts.import.limits".to_owned())
            .child(
                div()
                    .debug_selector(|| "hosts.import.counts".to_owned())
                    .child(caption_line(counts, metrics)),
            );
        if !preview.skipped().is_empty() {
            let mut skipped = div()
                .flex()
                .flex_col()
                .gap(metrics.scale(IMPORT_LINE_GAP))
                .debug_selector(|| "hosts.import.skipped".to_owned())
                .child(caption_line(
                    copy::fill(
                        words.skipped_title,
                        &[("count", &preview.skipped().len().to_string())],
                    ),
                    metrics,
                ));
            for session in preview.skipped().iter().take(SKIPPED_SHOWN) {
                skipped = skipped.child(caption_line(
                    copy::fill(
                        words.skipped_line,
                        &[("name", session.name()), ("reason", session.reason())],
                    ),
                    metrics,
                ));
            }
            if preview.skipped().len() > SKIPPED_SHOWN {
                skipped = skipped.child(caption_line(
                    format!("… +{}", preview.skipped().len() - SKIPPED_SHOWN),
                    metrics,
                ));
            }
            summary = summary.child(skipped);
        }
        if !preview.ignored_fields().is_empty() {
            let list: Vec<String> = preview
                .ignored_fields()
                .iter()
                .map(|(field, count)| format!("{field} ({count})"))
                .collect();
            summary = summary.child(
                div()
                    .debug_selector(|| "hosts.import.ignored".to_owned())
                    .whitespace_normal()
                    .child(caption_line(
                        copy::fill(words.ignored_line, &[("list", &list.join(", "))]),
                        metrics,
                    )),
            );
        }
        card = card.child(summary);

        // The search, the count, and the choice of every row at once.
        let rows = self.import.matching_rows();
        let mut search_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT))
            .debug_selector(|| "hosts.import.search".to_owned());
        if let Some(field) = &self.import_search {
            search_row = search_row.child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(SEARCH_MIN_WIDTH))
                    .child(field.clone()),
            );
        }
        search_row = search_row
            .child(
                div()
                    .flex_none()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "hosts.import.count".to_owned())
                    .child(SharedString::from(copy::fill(
                        copy::ux_for(self.workspace.locale()).import_count,
                        &[
                            ("shown", &rows.len().to_string()),
                            ("total", &review.rows().len().to_string()),
                        ],
                    ))),
            )
            .child(self.text_button(
                SharedString::from("hosts.import.select_all"),
                words.select_all,
                Variant::Ghost,
                cx,
                |view, cx| {
                    view.import.select_all_rows(true);
                    cx.notify();
                },
            ))
            .child(self.text_button(
                SharedString::from("hosts.import.select_none"),
                words.select_none,
                Variant::Ghost,
                cx,
                |view, cx| {
                    view.import.select_all_rows(false);
                    cx.notify();
                },
            ));
        card = card.child(search_row);

        let total = rows.len();
        let mut drawn = 0usize;
        let mut list = div()
            .flex()
            .flex_col()
            .w_full()
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER));
        for (index, row) in rows.into_iter().take(IMPORT_ROW_LIMIT) {
            list = list.child(self.client_import_row(index, row, cx));
            drawn += 1;
        }
        if drawn > 0 {
            card = card.child(list);
        }
        if total > drawn {
            card = card.child(
                div()
                    .debug_selector(|| "hosts.import.limited".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(SharedString::from(copy::fill(
                        copy::ux_for(self.workspace.locale()).import_row_limit,
                        &[("shown", &drawn.to_string()), ("total", &total.to_string())],
                    ))),
            );
        }
        card
    }

    /// One session of another client: its checkbox, what it is, and every reason a
    /// person should read before importing it.
    fn client_import_row(&self, index: usize, row: &ReviewRow, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let words = copy::import_for(self.workspace.locale());
        let candidate = row.candidate();
        let selectable = row.is_selectable();
        let check_selector = format!("hosts.import.check.{index}");
        let check = components::checkbox_target(row.is_selected(), metrics)
            .id(SharedString::from(check_selector.clone()))
            .debug_selector(move || check_selector.clone());
        let check = if selectable {
            check
                .on_click(cx.listener(move |view, _event, _window, cx| {
                    view.toggle_import_row(index, cx);
                }))
                .into_any_element()
        } else {
            check.opacity(0.4).cursor_default().into_any_element()
        };

        let mut detail = format!("{} · {}", candidate.protocol().label(), candidate.target());
        if let Some(group) = candidate.group() {
            detail.push_str(" · ");
            detail.push_str(&group.to_string());
        }

        let mut chips = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(metrics.scale(spacing::TIGHT));
        if !selectable {
            chips = chips.child(components::chip(words.blocked, Tone::Danger, metrics));
        }
        if row.duplicate().is_some() {
            chips = chips.child(
                div()
                    .debug_selector(move || format!("hosts.import.duplicate.{index}"))
                    .child(components::chip(
                        words.duplicate_chip,
                        Tone::Warning,
                        metrics,
                    )),
            );
        }
        let credential_missing =
            import_credential_missing(candidate, &|path| self.key_presence.missing(path));
        if credential_missing {
            let selector = format!("hosts.import.credential.{index}");
            chips = chips.child(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .tooltip(components::tooltip(words.credential_missing_tip))
                    .child(components::chip(
                        words.credential_missing,
                        Tone::Warning,
                        metrics,
                    )),
            );
        }

        let mut body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(metrics.scale(IMPORT_LINE_GAP))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.scale(spacing::TIGHT))
                    .child(div().min_w_0().child(components::stacked(
                        candidate.name().to_owned(),
                        detail,
                        metrics,
                    )))
                    .child(chips),
            );
        if let Some(duplicate) = row.duplicate() {
            let line = match duplicate {
                Duplicate::Name { existing } => {
                    copy::fill(words.duplicate_name, &[("name", existing)])
                }
                Duplicate::Endpoint { existing } => {
                    copy::fill(words.duplicate_endpoint, &[("name", existing)])
                }
                Duplicate::EarlierRow { row } => {
                    copy::fill(words.duplicate_row, &[("row", &(row + 1).to_string())])
                }
            };
            body = body.child(caption_line(line, metrics));
        }
        if let Some(problem) = candidate.problem() {
            body = body.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(Tone::Danger.text())
                    .child(SharedString::from(problem)),
            );
        }
        if candidate.credential_dropped() {
            body = body.child(caption_line(words.credential_dropped.to_owned(), metrics));
        }
        if let Some(path) = candidate
            .identity_file()
            .filter(|path| self.key_presence.missing(path))
        {
            body = body.child(caption_line(
                copy::fill(words.key_missing, &[("path", path)]),
                metrics,
            ));
        }
        if !candidate.tags().is_empty() {
            body = body.child(caption_line(
                copy::fill(words.tags_line, &[("tags", &candidate.tags().join(", "))]),
                metrics,
            ));
        }
        for note in candidate.notes() {
            body = body.child(caption_line(note.clone(), metrics));
        }

        div()
            .flex()
            .items_start()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || format!("hosts.import.row.{index}"))
            .child(check)
            .child(body)
    }

    /// The footer of the dialog for another client: the way out, and the import of the
    /// chosen rows with their count.
    pub(super) fn client_import_actions(&self, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let cancel = self.text_button(
            SharedString::from("hosts.import.close"),
            strings.host_cancel,
            Variant::Ghost,
            cx,
            |view, cx| view.close_import(cx),
        );
        let mut actions = components::modal_footer(metrics);
        let review = self
            .import
            .review()
            .filter(|_| self.import.error().is_none() || self.import.keeps_preview());
        let Some(review) = review else {
            return actions.child(cancel);
        };
        let chosen = review.selected_count();
        if chosen > 0 {
            return actions.child(cancel).child(self.text_button(
                SharedString::from("hosts.import.apply"),
                SharedString::from(format!("{} · {chosen}", strings.import_apply)),
                Variant::Primary,
                cx,
                |view, cx| view.apply_import(cx),
            ));
        }
        let reason = if review.preview().importable_count() > 0 {
            copy::import_for(self.workspace.locale()).nothing_chosen
        } else {
            strings.import_nothing
        };
        actions = actions.child(
            div()
                .debug_selector(|| "hosts.import.nothing".to_owned())
                .text_size(metrics.label_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .child(reason),
        );
        actions.child(cancel)
    }
}

// ---------------------------------------------------------------------------
// Test hooks
// ---------------------------------------------------------------------------

#[cfg(test)]
impl ShelluneView {
    /// Opens the import dialog on a client's source and a path, the way choosing the
    /// source and typing the path does.
    pub fn open_client_import_for_test(
        &mut self,
        client: ImportClient,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        self.open_import_on(ImportSource::Client(client), path.to_owned(), cx);
    }
}
