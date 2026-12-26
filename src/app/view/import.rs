//! Importing the saved sessions of other clients (R4).
//!
//! The import dialog reads one source at a time: an SSH configuration, or the sessions
//! PuTTY, Xshell, MobaXterm or SecureCRT saved, or a CSV file. Either is shown as a
//! review: one row per host or session with a checkbox, every importable row chosen
//! except the ones that repeat a saved connection (by name, or by address, port and
//! user) or an earlier row. The import button counts the chosen rows, and nothing else
//! is written - except, for an SSH configuration, the jump hosts a chosen host's chain
//! needs (see [`shellune_storage::ImportPreview::plan_chosen`]).
//!
//! Whatever the source, the hosts, the groups and the forwarding rules an import adds
//! are written as one change through [`ImportTransaction`]: when a write fails, every
//! file already written is put back and the preview stays, so the same rows can be
//! imported again. Passwords are never imported; a row whose connection will have no
//! way to sign in says "Credential missing" before it is imported, and the host list
//! keeps saying so afterwards (see [`crate::app::hosts::record_credential_missing`]).
//!
//! The dialog is used from the keyboard alone (R4): Tab walks the source chooser, the
//! path, the CSV template's button (for a CSV file), the search, the rows and the
//! footer's buttons. The chooser, the rows and the footer are one stop each, as a group
//! of radio buttons is: the arrows point, Enter or Space chooses, and Ctrl+A (Cmd+A) on
//! the rows chooses every row or none. Enter or Space on the template's button copies
//! the template.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Context, Div, FocusHandle, KeyDownEvent, ScrollHandle, SharedString, Window, canvas, div, px,
};
use shellune_storage::{
    Duplicate, ImportClient, ImportReview, ImportTransaction, ReviewRow, SourcePreview,
    TransactionError,
};

use super::proxy_form::StopKey;
use super::{IMPORT_LINE_GAP, ShelluneView, caption_line};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::hosts::{
    IMPORT_ROW_LIMIT, ImportSource, client_import_message, import_credential_missing,
};
use crate::app::icons::{self, Icon};
use crate::app::text_field::{TabStop, TextField};
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::workspace::SectionStatus;

/// The keyboard stops of the import dialog that take no text, where their arrows point,
/// and the dialog's scrolling body (R4).
pub(super) struct ImportControls {
    /// The source chooser.
    source: FocusHandle,
    /// The button that copies the CSV template.
    template: FocusHandle,
    /// The rows of another client's review.
    rows: FocusHandle,
    /// The footer's buttons.
    actions: FocusHandle,
    /// The source the arrows point at, by its place in [`ImportSource::ALL`].
    source_cursor: Option<usize>,
    /// The row the arrows point at, by its place among the rows drawn.
    row_cursor: Option<usize>,
    /// The footer button the arrows point at, by its place among the buttons.
    action_cursor: Option<usize>,
    /// Reveal each new keyboard target once, without fighting manual scrolling.
    revealed: Rc<Cell<Option<ImportFocus>>>,
    /// The dialog's scrolling body.
    scroll: ScrollHandle,
    /// A failure the next commit reports instead of writing, for the tests.
    #[cfg(test)]
    commit_fault: Option<TransactionError>,
}

impl ImportControls {
    pub(super) fn new(cx: &mut gpui::App) -> Self {
        Self {
            source: cx.focus_handle().tab_stop(true),
            template: cx.focus_handle().tab_stop(true),
            rows: cx.focus_handle().tab_stop(true),
            actions: cx.focus_handle().tab_stop(true),
            source_cursor: None,
            row_cursor: None,
            action_cursor: None,
            revealed: Rc::new(Cell::new(None)),
            scroll: ScrollHandle::new(),
            #[cfg(test)]
            commit_fault: None,
        }
    }

    /// Forgets where the arrows point, for a dialog that shows something else now.
    pub(super) fn reset(&mut self) {
        self.source_cursor = None;
        self.row_cursor = None;
        self.action_cursor = None;
        self.revealed.set(None);
    }

    /// Whether `handle` is one of the stops.
    pub(super) fn owns(&self, handle: &FocusHandle) -> bool {
        handle == &self.source
            || handle == &self.template
            || handle == &self.rows
            || handle == &self.actions
    }

    /// The stop the dialog gives the keyboard to when it opens.
    pub(super) fn first(&self) -> &FocusHandle {
        &self.source
    }

    /// The dialog's scrolling body.
    pub(super) fn scroll(&self) -> ScrollHandle {
        self.scroll.clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportFocus {
    Sources,
    Path,
    Template,
    Search,
    Row(usize),
}

/// One button of the import dialog's footer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImportAction {
    /// Close the dialog.
    Cancel,
    /// Import what the preview offers or the rows chosen.
    Apply,
}

/// How many skipped sessions the review names before it only counts the rest.
const SKIPPED_SHOWN: usize = 12;

/// Reserve enough room to read the filter alongside the result count.
const SEARCH_MIN_WIDTH: f32 = 160.0;

type ImportRowRenderer<T> =
    fn(&ShelluneView, usize, usize, &T, bool, &mut Context<ShelluneView>) -> Div;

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
        self.import_controls.reset();
        self.import_controls
            .scroll
            .set_offset(gpui::Point::default());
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
        self.import_controls.row_cursor = None;
        self.import_controls.action_cursor = None;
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
            #[cfg(test)]
            let committed = match self.import_controls.commit_fault.take() {
                Some(fault) => Err(fault),
                None => transaction.commit(),
            };
            #[cfg(not(test))]
            let committed = transaction.commit();
            match committed {
                Ok(outcome) => (outcome.hosts, outcome.groups, outcome.forwards),
                Err(
                    error @ TransactionError::Write {
                        restored: false, ..
                    },
                ) => {
                    self.reread_after_partial_import(cx);
                    return Err(copy::fill(
                        copy::import_for(self.workspace.locale()).partly_written,
                        &[("reason", &error.to_string())],
                    ));
                }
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

    /// Why an import transaction wrote nothing.
    fn import_failure_text(&self, error: &TransactionError) -> String {
        copy::fill(
            copy::import_for(self.workspace.locale()).rolled_back,
            &[("reason", &error.to_string())],
        )
    }

    /// Reads the hosts, the groups and the forwarding rules again after a write that
    /// failed part-way and could not put every file back.
    ///
    /// What the window holds is then no longer what the files hold: some of the import
    /// may be on disk. The files are the authority, so the window takes them as they
    /// are now; a file that cannot be read holds every save back, as at start-up (R7).
    /// A review on screen is laid over them again, so a row that did land is marked as
    /// a duplicate and left out.
    fn reread_after_partial_import(&mut self, cx: &mut Context<Self>) {
        self.reload_hosts(cx);
        self.restore_groups();
        self.reload_forwards();
        self.key_presence.forget();
        self.hosts.retain_selected(&self.book);
        self.note_data_changed(cx);
        if let Some(review) = self.import.review() {
            let preview = review.preview().clone();
            self.import
                .set_review(ImportReview::new(preview, &self.book));
            self.import_controls.row_cursor = None;
        } else if let Some(preview) = self.import.preview().cloned() {
            self.import.set_preview(preview, &self.book);
            self.import_controls.row_cursor = None;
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
    ///
    /// The choice is one keyboard stop, as a group of radio buttons is: the arrows point
    /// at a source, which is ringed, and Enter or Space reads from it (R4).
    pub(super) fn import_source_chooser(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let words = copy::import_for(self.workspace.locale());
        let current = self.import.source();
        let keyed = self.import_controls.source.is_focused(window);
        let pointed = self.import_source_pointed();
        let mut track = components::segmented(metrics)
            .flex_1()
            .track_focus(&self.import_controls.source)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.import_source_key(event, window, cx);
            }));
        for (index, source) in ImportSource::ALL.into_iter().enumerate() {
            let label: SharedString = match source {
                ImportSource::SshConfig => words.source_ssh.into(),
                ImportSource::Client(client) => client.label().into(),
            };
            let selector = format!("hosts.import.source.{}", source.key());
            let id = SharedString::from(selector.clone());
            track = track.child(
                components::segment(label, source == current, metrics)
                    .flex_grow()
                    .justify_center()
                    .px(metrics.space(spacing::NARROW))
                    .when(keyed && index == pointed, |segment| {
                        segment.border_color(theme::swatch(palette::ACCENT))
                    })
                    .id(id)
                    .debug_selector(move || selector.clone())
                    .on_click(cx.listener(move |view, _event, window, cx| {
                        view.import_controls.source_cursor = None;
                        window.focus(&view.import_controls.source);
                        view.select_import_source(source, cx);
                    })),
            );
        }
        components::field_row(words.source_label, metrics)
            .relative()
            .when(keyed, |row| {
                row.child(self.import_focus_anchor(ImportFocus::Sources))
            })
            .w_full()
            .debug_selector(|| "hosts.import.sources".to_owned())
            .child(track)
    }

    /// The button that copies the CSV template, a keyboard stop of its own: Enter or
    /// Space copies, Tab leaves (R4).
    fn csv_template_button(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let words = copy::import_for(self.workspace.locale());
        let keyed = self.import_controls.template.is_focused(window);
        self.text_button(
            SharedString::from("hosts.import.csv.template"),
            words.csv_template,
            Variant::Ghost,
            cx,
            |view, cx| view.copy_csv_template(cx),
        )
        .relative()
        .when(keyed, |button| {
            button.child(self.import_focus_anchor(ImportFocus::Template))
        })
        .track_focus(&self.import_controls.template)
        .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
            view.import_template_key(event, window, cx);
        }))
        .when(keyed, |button| {
            button.border_color(theme::swatch(palette::ACCENT))
        })
    }

    /// Puts the CSV template on the clipboard and says so.
    fn copy_csv_template(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            shellune_storage::import::csv::CSV_TEMPLATE.to_owned(),
        ));
        let title = copy::import_for(self.workspace.locale()).csv_template_copied;
        self.toast(Tone::Positive, title, None, cx);
    }

    /// What the dialog shows for another client, under the path row.
    pub(super) fn client_import_body(
        &self,
        mut card: Div,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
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
                    .child(self.csv_template_button(window, cx)),
            );
        }

        card = card.children(self.import_error_banner());
        let Some(review) = self.import.review() else {
            return card;
        };
        let preview = review.preview();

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
            .child(self.import_summary(preview.origin().to_owned(), caption_line(counts, metrics)));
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

        self.import_review_rows(
            card,
            self.import.matching_rows(),
            review.rows().len(),
            Self::client_import_row,
            window,
            cx,
        )
    }

    /// A parse error has no preview. A failed write keeps the selections and
    /// explains the transaction's actual outcome, including partial restores.
    pub(super) fn import_error_banner(&self) -> Option<Div> {
        let error = self.import.error()?;
        let metrics = self.metrics();
        Some(
            components::banner(Tone::Danger, metrics)
                .debug_selector(|| "hosts.import.error".to_owned())
                .min_w_0()
                .when(!self.import.keeps_preview(), |banner| {
                    banner.child(
                        div()
                            .font_weight(metrics.title_weight())
                            .text_color(Tone::Danger.text())
                            .child(self.strings().import_error_title),
                    )
                })
                .child(
                    div()
                        .whitespace_normal()
                        .text_size(metrics.caption_size())
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(error.to_owned())),
                ),
        )
    }

    /// Name the actual source returned by the reader. The full origin remains
    /// available even when the preview came from a registry or a folder.
    pub(super) fn import_summary(&self, origin: String, counts: impl IntoElement) -> Div {
        let metrics = self.metrics();
        let name = std::path::Path::new(&origin)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&origin)
            .to_owned();
        div()
            .flex()
            .items_center()
            .w_full()
            .min_w_0()
            .gap(metrics.space(spacing::TIGHT))
            .child(
                div()
                    .id("hosts.import.source")
                    .debug_selector(|| "hosts.import.source".to_owned())
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .tooltip(components::tooltip(origin))
                    .child(
                        icons::icon(
                            if self.import.source().reads_folders() {
                                Icon::FolderOpen
                            } else {
                                Icon::File
                            },
                            metrics.small_icon_size(),
                            theme::swatch(palette::TEXT_MUTED),
                        )
                        .flex_none(),
                    )
                    .child(div().flex_none().child(self.strings().import_source_label))
                    .child(div().min_w_0().truncate().child(SharedString::from(name))),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "hosts.import.counts".to_owned())
                    .child(counts),
            )
    }

    /// Both preview kinds retain file indices through filtering. Count only
    /// rows the user can see, and offer to restore a filtered-out list.
    pub(super) fn import_review_rows<T>(
        &self,
        mut card: Div,
        rows: Vec<(usize, &T)>,
        source_count: usize,
        render_row: ImportRowRenderer<T>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let ux = copy::ux_for(self.workspace.locale());
        let total = rows.len();
        let drawn = total.min(IMPORT_ROW_LIMIT);
        let mut search = div()
            .flex()
            .items_center()
            .gap(metrics.space(spacing::TIGHT))
            .w_full()
            .min_w_0()
            .debug_selector(|| "hosts.import.search".to_owned());
        if let Some(field) = &self.import_search {
            search = search.child(
                div()
                    .flex_1()
                    .min_w(metrics.scale(SEARCH_MIN_WIDTH))
                    .relative()
                    .when(field.read(cx).focus_handle().is_focused(window), |row| {
                        row.child(self.import_focus_anchor(ImportFocus::Search))
                    })
                    .debug_selector(|| "hosts.import.search.field".to_owned())
                    .child(field.clone()),
            );
        }
        search = search.child(
            div()
                .flex_none()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_MUTED))
                .debug_selector(|| "hosts.import.count".to_owned())
                .child(SharedString::from(copy::fill(
                    ux.import_count,
                    &[
                        ("shown", &drawn.to_string()),
                        ("total", &source_count.to_string()),
                    ],
                ))),
        );
        if total == 0 {
            if source_count == 0 {
                return card;
            }
            return card.child(search).child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(metrics.space(spacing::TIGHT))
                    .py(metrics.space(spacing::SNUG))
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_MUTED))
                    .debug_selector(|| "hosts.import.search.empty".to_owned())
                    .child(ux.picker_no_match)
                    .child(
                        components::compact_button(ux.clear_filter, Variant::Secondary, metrics)
                            .id("hosts.import.search.clear")
                            .debug_selector(|| "hosts.import.search.clear".to_owned())
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(field) = &this.import_search {
                                    field.update(cx, |field, cx| field.set_text("", cx));
                                    window.focus(field.read(cx).focus_handle());
                                }
                                this.import_controls.row_cursor = None;
                                this.import_controls
                                    .scroll
                                    .set_offset(gpui::Point::default());
                                cx.notify();
                            })),
                    ),
            );
        }

        card = card.child(self.import_choice_buttons(search, cx));
        if total > drawn {
            card = card.child(
                div()
                    .debug_selector(|| "hosts.import.limited".to_owned())
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::WARNING))
                    .child(SharedString::from(copy::fill(
                        ux.import_row_limit,
                        &[("shown", &drawn.to_string()), ("total", &total.to_string())],
                    ))),
            );
        }
        let (mut list, pointed, keyed) = self.import_row_list(total, window, cx);
        for (position, (index, row)) in rows.into_iter().take(drawn).enumerate() {
            list = list.child(render_row(
                self,
                index,
                position,
                row,
                keyed && position == pointed,
                cx,
            ));
        }
        card.child(list)
    }

    /// Show the full host name and target on hover when a long address,
    /// group, or identity path cannot fit beside the status indicators.
    pub(super) fn import_row_target(
        &self,
        index: usize,
        name: &str,
        target: String,
    ) -> gpui::Stateful<Div> {
        let hint = format!("{name} · {target}");
        components::stacked(name.to_owned(), target, self.metrics())
            .flex_1()
            .id(("hosts.import.target", index))
            .debug_selector(move || format!("hosts.import.target.{index}"))
            .tooltip(components::tooltip(hint))
    }

    /// These options affect the next connection and must stay readable even
    /// if a path or target was too long for the row.
    pub(super) fn import_ssh_options(&self, host: &shellune_storage::ImportedHost) -> Option<Div> {
        use shellune_core::{SshSecurityProfile, X11Forwarding};
        let strings = self.strings();
        let mut details = Vec::new();
        if let Some(mode) = host.x11() {
            let value = match mode {
                X11Forwarding::Off => strings.x11_off_label,
                X11Forwarding::Restricted => strings.x11_restricted_label,
                X11Forwarding::Trusted => strings.x11_trusted_label,
            };
            details.push(format!("{} · {value}", strings.x11_label));
        }
        if let Some(forward) = host.forward_agent() {
            let value = if forward {
                strings.agent_forward_on_label
            } else {
                strings.agent_forward_off_label
            };
            details.push(format!("{} · {value}", strings.agent_forward_label));
        }
        if let Some(profile) = host.security_profile() {
            let security = copy::security_for(self.workspace.locale());
            let label = match profile {
                SshSecurityProfile::Modern => security.ssh_profile_modern,
                SshSecurityProfile::StrictPostQuantum => security.ssh_profile_strict_pq,
                SshSecurityProfile::LegacyCompat => security.ssh_profile_legacy,
            };
            details.push(format!("{} · {label}", security.ssh_profile_title));
        }
        (!details.is_empty()).then(|| {
            caption_line(details.join("    "), self.metrics())
                .debug_selector(|| "hosts.import.ssh_options".to_owned())
        })
    }

    /// One session of another client: its checkbox, what it is, and every reason a
    /// person should read before importing it.
    ///
    /// `index` is the row's place in the source and `position` its place among the rows
    /// drawn; `ringed` marks the row the arrows point at while the rows hold the keys.
    fn client_import_row(
        &self,
        index: usize,
        position: usize,
        row: &ReviewRow,
        ringed: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let metrics = self.metrics();
        let words = copy::import_for(self.workspace.locale());
        let candidate = row.candidate();
        let selectable = row.is_selectable();
        let check = self.import_row_check(index, position, row.is_selected(), selectable, cx);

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
                    .child(self.import_row_target(index, candidate.name(), detail))
                    .child(chips),
            );
        if let Some(duplicate) = row.duplicate() {
            body = body.child(caption_line(self.import_duplicate_text(duplicate), metrics));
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

        let line = div()
            .relative()
            .flex()
            .items_start()
            .gap(metrics.scale(spacing::TIGHT))
            .w_full()
            .px(metrics.scale(spacing::SNUG))
            .py(metrics.scale(spacing::TIGHT))
            .border_b_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(move || format!("hosts.import.row.{index}"));
        self.ring_import_row(line, ringed, position)
            .child(check)
            .child(body)
    }

    /// The buttons that choose every row or none, after the search row's own children.
    pub(super) fn import_choice_buttons(&self, search_row: Div, cx: &mut Context<Self>) -> Div {
        let words = copy::import_for(self.workspace.locale());
        search_row
            .child(
                self.text_button(
                    SharedString::from("hosts.import.select_all"),
                    words.select_all,
                    Variant::Ghost,
                    cx,
                    |view, cx| {
                        view.import.select_all_rows(true);
                        cx.notify();
                    },
                )
                .tooltip(components::tooltip(words.all_rows_hint)),
            )
            .child(
                self.text_button(
                    SharedString::from("hosts.import.select_none"),
                    words.select_none,
                    Variant::Ghost,
                    cx,
                    |view, cx| {
                        view.import.select_all_rows(false);
                        cx.notify();
                    },
                )
                .tooltip(components::tooltip(words.all_rows_hint)),
            )
    }

    /// The list the rows are drawn into, which is the rows' keyboard stop, with the
    /// place among the drawn rows the arrows point at and whether the stop holds the
    /// keys. `total` is how many rows match the search.
    pub(super) fn import_row_list(
        &self,
        total: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Div, usize, bool) {
        let keyed = self.import_controls.rows.is_focused(window);
        let pointed = self
            .import_controls
            .row_cursor
            .unwrap_or(0)
            .min(total.min(IMPORT_ROW_LIMIT).saturating_sub(1));
        let list = div()
            .flex()
            .flex_col()
            .w_full()
            .border_t_1()
            .border_color(theme::swatch(palette::BORDER))
            .debug_selector(|| "hosts.import.rows".to_owned())
            .track_focus(&self.import_controls.rows)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.import_rows_key(event, window, cx);
            }));
        (list, pointed, keyed)
    }

    /// The checkbox of one row: `index` is the row's place in the source, `position`
    /// its place among the rows drawn. A row that cannot be imported has a dimmed box
    /// that does nothing.
    pub(super) fn import_row_check(
        &self,
        index: usize,
        position: usize,
        checked: bool,
        selectable: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let check_selector = format!("hosts.import.check.{index}");
        let check = components::checkbox_target(checked, self.metrics())
            .id(SharedString::from(check_selector.clone()))
            .debug_selector(move || check_selector.clone());
        if selectable {
            check
                .on_click(cx.listener(move |view, _event, window, cx| {
                    // The keys follow the pointer: the rows' stop now points here.
                    view.import_controls.row_cursor = Some(position);
                    window.focus(&view.import_controls.rows);
                    view.toggle_import_row(index, cx);
                }))
                .into_any_element()
        } else {
            check.opacity(0.4).cursor_default().into_any_element()
        }
    }

    /// What a row repeats, as the line under it says.
    pub(super) fn import_duplicate_text(&self, duplicate: &Duplicate) -> String {
        let words = copy::import_for(self.workspace.locale());
        match duplicate {
            Duplicate::Name { existing } => copy::fill(words.duplicate_name, &[("name", existing)]),
            Duplicate::Endpoint { existing } => {
                copy::fill(words.duplicate_endpoint, &[("name", existing)])
            }
            Duplicate::EarlierRow { row } => {
                copy::fill(words.duplicate_row, &[("row", &(row + 1).to_string())])
            }
        }
    }

    /// The keyboard can leave the bottom of a long file for the filter,
    /// path or chooser. Reveal that control once, just like a newly focused row.
    fn import_focus_anchor(&self, target: ImportFocus) -> impl IntoElement + use<> {
        let revealed = self.import_controls.revealed.clone();
        let scroll = self.import_controls.scroll.clone();
        let margin = self.metrics().space(spacing::TIGHT);
        canvas(
            move |bounds, window, _| {
                let view = scroll.bounds();
                if view.size.height <= px(0.) || revealed.replace(Some(target)) == Some(target) {
                    return;
                }
                let mut offset = scroll.offset();
                let above = view.top() - bounds.top() + margin;
                let below = bounds.bottom() + margin - view.bottom();
                if target == ImportFocus::Sources {
                    offset.y = px(0.);
                } else if above > px(0.) {
                    offset.y += above;
                } else if below > px(0.) {
                    offset.y -= below.min(-above);
                } else {
                    return;
                }
                offset.y = offset
                    .y
                    .clamp(-scroll.max_offset().height.max(px(0.)), px(0.));
                if scroll.offset() != offset {
                    scroll.set_offset(offset);
                    window.refresh();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
    }

    pub(super) fn import_path_anchor(&self) -> impl IntoElement + use<> {
        self.import_focus_anchor(ImportFocus::Path)
    }

    /// Distinguish the keyboard cursor from checked rows.
    pub(super) fn ring_import_row(&self, line: Div, ringed: bool, position: usize) -> Div {
        line.when(ringed, |row| {
            row.bg(theme::swatch(palette::SURFACE_SELECTED))
                .border_l_2()
                .border_color(theme::swatch(palette::ACCENT))
                .child(self.import_focus_anchor(ImportFocus::Row(position)))
        })
    }

    /// Keep the total selection explicit when filtering or the preview limit
    /// hides selected rows. The transaction still uses the complete selection.
    fn hidden_import_selection(&self, chosen: usize) -> usize {
        let source_count = self.import.review().map_or_else(
            || self.import.ssh_rows().len(),
            |review| review.rows().len(),
        );
        if self.import.search().trim().is_empty() && source_count <= IMPORT_ROW_LIMIT {
            return 0;
        }
        let drawn = self.import_drawn_rows();
        let visible = if let Some(review) = self.import.review() {
            drawn
                .into_iter()
                .filter(|&idx| review.rows()[idx].is_selected())
                .count()
        } else {
            drawn
                .into_iter()
                .filter(|&idx| self.import.ssh_rows()[idx].is_chosen())
                .count()
        };
        chosen.saturating_sub(visible)
    }

    fn submit_import_review(&mut self, cx: &mut Context<Self>) {
        self.apply_import(cx);
        if self.import.error().is_some() {
            // A failed write leaves the preview in place. Make the error
            // visible even if the last review row was at the bottom.
            self.import_controls
                .scroll
                .set_offset(gpui::Point::default());
        }
    }

    /// Keep the file result, retry selection and cancel action independent of
    /// the scroll position. The keyboard and pointer use the same actions.
    pub(super) fn import_actions(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let metrics = self.metrics();
        let strings = self.strings();
        let words = copy::import_for(self.workspace.locale());
        let cancel = self.ring_import_action(
            self.text_button(
                SharedString::from("hosts.import.close"),
                strings.host_cancel,
                Variant::Ghost,
                cx,
                |view, cx| view.close_import(cx),
            ),
            false,
            window,
        );
        let mut actions = self.import_footer_stop(components::modal_footer(metrics), cx);
        if !self.import.keeps_preview() {
            return actions.child(cancel);
        }
        let chosen = self.import.selected_count();
        if chosen > 0 {
            let hidden = self.hidden_import_selection(chosen);
            if hidden > 0 {
                actions = actions.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "hosts.import.hidden".to_owned())
                        .text_size(metrics.caption_size())
                        .text_color(Tone::Warning.text())
                        .child(SharedString::from(copy::fill(
                            words.hidden_chosen,
                            &[("count", &hidden.to_string())],
                        ))),
                );
            }
            return actions.child(cancel).child(self.ring_import_action(
                self.text_button(
                    SharedString::from("hosts.import.apply"),
                    SharedString::from(format!("{} · {chosen}", strings.import_apply)),
                    Variant::Primary,
                    cx,
                    |view, cx| view.submit_import_review(cx),
                ),
                true,
                window,
            ));
        }
        let reason = if let Some(preview) = self.import.preview() {
            let all_saved = preview
                .hosts()
                .iter()
                .zip(self.import.ssh_rows())
                .filter(|(host, _)| host.is_importable())
                .all(|(_, row)| {
                    matches!(
                        row.duplicate(),
                        Some(Duplicate::Name { .. } | Duplicate::Endpoint { .. })
                    )
                });
            if preview.importable_count() == 0 {
                strings.import_nothing
            } else if all_saved {
                strings.import_all_saved
            } else {
                words.nothing_chosen
            }
        } else if self
            .import
            .review()
            .is_some_and(|review| review.preview().importable_count() > 0)
        {
            words.nothing_chosen
        } else {
            strings.import_nothing
        };
        actions
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "hosts.import.nothing".to_owned())
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .child(reason),
            )
            .child(cancel)
    }
}

// ---------------------------------------------------------------------------
// The keyboard (R4)
// ---------------------------------------------------------------------------

impl ShelluneView {
    /// Whether the footer offers "Import" now: an SSH configuration whose plan writes
    /// something, or a review with a row chosen.
    pub(super) fn import_can_apply(&self) -> bool {
        if !self.import.keeps_preview() {
            return false;
        }
        match self.import.source() {
            ImportSource::SshConfig => {
                self.import.preview().is_some() && self.import.selected_count() > 0
            }
            ImportSource::Client(_) => self
                .import
                .review()
                .is_some_and(|review| review.selected_count() > 0),
        }
    }

    /// The footer's buttons, in drawn order.
    fn import_footer_actions(&self) -> Vec<ImportAction> {
        if self.import_can_apply() {
            vec![ImportAction::Cancel, ImportAction::Apply]
        } else {
            vec![ImportAction::Cancel]
        }
    }

    /// The footer button the arrows point at: the one they moved to, else the last,
    /// which is "Import" when it is offered.
    fn import_action_pointed(&self, count: usize) -> usize {
        let last = count.saturating_sub(1);
        self.import_controls.action_cursor.unwrap_or(last).min(last)
    }

    /// The source the arrows point at: the one they moved to, else the chosen one.
    fn import_source_pointed(&self) -> usize {
        self.import_controls.source_cursor.unwrap_or_else(|| {
            ImportSource::ALL
                .iter()
                .position(|source| *source == self.import.source())
                .unwrap_or(0)
        })
    }

    /// The rows drawn now - sessions of a review, or hosts of an SSH configuration -
    /// by their place in the source.
    fn import_drawn_rows(&self) -> Vec<usize> {
        if self.import.source().client().is_some() {
            self.import
                .matching_rows()
                .into_iter()
                .take(IMPORT_ROW_LIMIT)
                .map(|(index, _)| index)
                .collect()
        } else {
            self.import
                .matching()
                .into_iter()
                .take(IMPORT_ROW_LIMIT)
                .map(|(index, _)| index)
                .collect()
        }
    }

    /// The Tab stops of the import dialog on screen now, in drawn order: the source
    /// chooser, the path, the CSV template's button for a CSV file, then - while a
    /// reading is shown - the search and the rows, and last the footer's buttons.
    pub(super) fn import_tab_stops(&self) -> Vec<TabStop> {
        if !self.import.is_open() {
            return Vec::new();
        }
        let mut stops = vec![TabStop::Control(self.import_controls.source.clone())];
        if let Some(path) = &self.import_path {
            stops.push(TabStop::Field(path.clone()));
        }
        if self.import.source() == ImportSource::Client(ImportClient::Csv) {
            stops.push(TabStop::Control(self.import_controls.template.clone()));
        }
        if !self.import.ssh_rows().is_empty()
            || self.import.review().is_some_and(|r| !r.rows().is_empty())
        {
            if let Some(search) = &self.import_search {
                stops.push(TabStop::Field(search.clone()));
            }
            if !self.import_drawn_rows().is_empty() {
                stops.push(TabStop::Control(self.import_controls.rows.clone()));
            }
        }
        stops.push(TabStop::Control(self.import_controls.actions.clone()));
        stops
    }

    /// Wires Tab and Shift+Tab of one of the dialog's text fields to the dialog's ring.
    pub(super) fn wire_import_field_tab(
        &self,
        field: &gpui::Entity<TextField>,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        TextField::wire_dynamic_tab_stops(
            std::slice::from_ref(field),
            move |app| {
                view.upgrade()
                    .map(|view| view.read(app).import_tab_stops())
                    .unwrap_or_default()
            },
            cx,
        );
    }

    /// Moves the keyboard from one of the dialog's stops to the next one, or the
    /// previous one.
    fn leave_import_stop(
        &mut self,
        handle: &FocusHandle,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stops = self.import_tab_stops();
        if let Some(index) = stops.iter().position(|stop| stop.is_control(handle)) {
            TabStop::step(&stops, index, back, window, cx);
        }
        self.import_controls.reset();
        cx.notify();
    }

    /// Gives the keyboard to the dialog's first stop (or its last, for Shift+Tab) when
    /// Tab is pressed while nothing of the dialog holds it. Returns whether it did.
    pub(super) fn enter_import_ring(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = &event.keystroke.modifiers;
        if event.keystroke.key != "tab"
            || modifiers.control
            || modifiers.alt
            || modifiers.platform
            || !self.import.is_open()
            || !self.root_focus.is_focused(window)
        {
            return false;
        }
        let stops = self.import_tab_stops();
        let stop = if modifiers.shift {
            stops.last()
        } else {
            stops.first()
        };
        let Some(stop) = stop else {
            return false;
        };
        // The last stop is the footer; the first is the chooser. Either answers its own
        // next Tab with the same ring.
        match stop {
            TabStop::Field(field) => {
                let handle = field.read(cx).focus_handle().clone();
                window.focus(&handle);
            }
            TabStop::Control(handle) => window.focus(handle),
        }
        cx.notify();
        true
    }

    /// A key on the source chooser: arrows point, Enter or Space chooses, Tab leaves.
    fn import_source_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let count = ImportSource::ALL.len();
        let at = self.import_source_pointed().min(count - 1);
        match key {
            StopKey::Tab { back } => {
                let handle = self.import_controls.source.clone();
                self.leave_import_stop(&handle, back, window, cx);
            }
            StopKey::Choose if event.is_held => {}
            StopKey::Choose => {
                self.import_controls.source_cursor = None;
                self.select_import_source(ImportSource::ALL[at], cx);
                cx.notify();
            }
            moving => {
                self.import_controls.source_cursor = Some(moving.moved(at, count));
                cx.notify();
            }
        }
    }

    /// A key on the CSV template's button: Enter or Space copies the template, Tab
    /// leaves.
    fn import_template_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match StopKey::of(event) {
            Some(StopKey::Tab { back }) => {
                cx.stop_propagation();
                let handle = self.import_controls.template.clone();
                self.leave_import_stop(&handle, back, window, cx);
            }
            Some(StopKey::Choose) => {
                cx.stop_propagation();
                if !event.is_held {
                    self.copy_csv_template(cx);
                }
            }
            // A lone button has nothing for the arrows to point at.
            _ => {}
        }
    }

    /// A key on the rows: arrows point, Enter or Space chooses the row or leaves it
    /// out, Ctrl+A (Cmd+A) chooses every row or none, Tab leaves.
    fn import_rows_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if event.keystroke.key == "a" && modifiers.secondary() && !modifiers.alt && !modifiers.shift
        {
            cx.stop_propagation();
            if event.is_held {
                return;
            }
            let every = self.import.every_row_chosen();
            self.import.select_all_rows(!every);
            cx.notify();
            return;
        }
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let rows = self.import_drawn_rows();
        let at = self
            .import_controls
            .row_cursor
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        match key {
            StopKey::Tab { back } => {
                let handle = self.import_controls.rows.clone();
                self.leave_import_stop(&handle, back, window, cx);
            }
            StopKey::Choose if event.is_held => {}
            StopKey::Choose => {
                if let Some(row) = rows.get(at) {
                    self.import.toggle_row(*row);
                }
                self.import_controls.row_cursor = Some(at);
                cx.notify();
            }
            moving => {
                self.import_controls.row_cursor = Some(moving.moved(at, rows.len()));
                cx.notify();
            }
        }
    }

    /// A key on the footer: arrows point at a button, Enter or Space presses it, Tab
    /// leaves.
    fn import_actions_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let actions = self.import_footer_actions();
        let at = self.import_action_pointed(actions.len());
        match key {
            StopKey::Tab { back } => {
                let handle = self.import_controls.actions.clone();
                self.leave_import_stop(&handle, back, window, cx);
            }
            StopKey::Choose if event.is_held => {}
            StopKey::Choose => {
                self.import_controls.action_cursor = None;
                match actions.get(at) {
                    Some(ImportAction::Apply) => self.submit_import_review(cx),
                    Some(ImportAction::Cancel) => self.close_import(cx),
                    None => {}
                }
            }
            moving => {
                self.import_controls.action_cursor = Some(moving.moved(at, actions.len()));
                cx.notify();
            }
        }
    }

    /// The dialog's footer as one keyboard stop.
    pub(super) fn import_footer_stop(&self, footer: Div, cx: &mut Context<Self>) -> Div {
        footer
            .debug_selector(|| "hosts.import.actions".to_owned())
            .track_focus(&self.import_controls.actions)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.import_actions_key(event, window, cx);
            }))
    }

    /// Rings a footer button while the footer holds the keys and the arrows point at
    /// it: "Import" when `apply`, else "Cancel".
    pub(super) fn ring_import_action(
        &self,
        button: gpui::Stateful<Div>,
        apply: bool,
        window: &Window,
    ) -> gpui::Stateful<Div> {
        // Only a footer holding the keys rings anything, so the plan behind the
        // buttons is not worked out again on every frame.
        if !self.import_controls.actions.is_focused(window) {
            return button;
        }
        let actions = self.import_footer_actions();
        let pointed = actions.get(self.import_action_pointed(actions.len()));
        let wanted = if apply {
            ImportAction::Apply
        } else {
            ImportAction::Cancel
        };
        let ringed = pointed == Some(&wanted);
        button.when(ringed, |button| {
            button.border_color(theme::swatch(palette::ACCENT))
        })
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
