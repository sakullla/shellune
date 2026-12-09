//! Saves refused while a data file could not be read (R7).
//!
//! A hosts, groups, forwards or saved-commands file that could not be read - damaged,
//! or written by a newer Shellune - is somebody's data, not an empty list. The window
//! holds an empty stand-in for it, and writing that stand-in (or anything computed
//! from it) would replace the file. So while any of the four could not be read:
//!
//! * every write of the hosts file, the forwarding rules and the group tree is
//!   refused before it touches the disk - a new or edited host, a favourite, a recent
//!   connection, an import, a forwarding rule, a group change - and the files stay
//!   byte for byte as they are;
//! * the places those saves start from say why and offer "Retry reading", which reads
//!   the files that failed again: a file that was repaired (or a build that reads it)
//!   lifts the refusal, nothing else does.
//!
//! The saved-commands library keeps its own guard ([`crate::app::snippets`]); it is
//! counted here because the refusal covers every one of the four files at once.

use gpui::prelude::*;
use gpui::{Context, Div, SharedString, div};

use super::ShelluneView;
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::snippets::SnippetLibrary;
use crate::app::theme::{self, Tone, palette, spacing};
use crate::app::workspace::SectionStatus;

/// The outcome of a write that may be refused while a data file could not be read.
#[derive(Debug)]
pub(super) enum GuardedWrite<E> {
    /// Refused before anything was written, with the reason in the window's language.
    Refused(String),
    /// The storage layer's own failure.
    Failed(E),
}

impl<E: std::fmt::Display> std::fmt::Display for GuardedWrite<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            Self::Failed(error) => error.fmt(f),
        }
    }
}

impl ShelluneView {
    /// The data sets whose file could not be read, by their storage key, with the
    /// reason each read gave.
    pub(super) fn unreadable_data(&self) -> Vec<(&'static str, String)> {
        let mut unreadable = Vec::new();
        if let SectionStatus::Failed(failure) = self.workspace.hosts().status() {
            unreadable.push(("hosts", failure.reason().to_owned()));
        }
        if let Some(problem) = &self.groups_unreadable {
            unreadable.push(("groups", problem.clone()));
        }
        if let Some(problem) = self.forwards.load_error() {
            unreadable.push(("forwards", problem.to_owned()));
        }
        if let Some(problem) = self.snippets.read_problem() {
            unreadable.push(("snippets", problem.to_owned()));
        }
        unreadable
    }

    /// Whether the hosts file could not be read, so the window's book is an empty
    /// stand-in rather than the saved records.
    ///
    /// Nothing may be inferred from that stand-in: in particular, a vault save must
    /// not treat every remembered host password as one nobody asks for any more.
    pub(super) fn hosts_load_blocked(&self) -> bool {
        matches!(self.workspace.hosts().status(), SectionStatus::Failed(_))
    }

    /// Why a save of hosts, groups, forwards or an import is refused now, or `None`
    /// when every one of the files was read.
    pub(super) fn data_write_refusal(&self) -> Option<String> {
        let unreadable = self.unreadable_data();
        if unreadable.is_empty() {
            return None;
        }
        let locale = self.workspace.locale();
        let keys: Vec<&str> = unreadable.iter().map(|(key, _)| *key).collect();
        Some(copy::fill(
            copy::guard_for(locale).refused,
            &[("list", &copy::dataset_list(&keys, locale))],
        ))
    }

    /// Refuses a save that starts while a file could not be read, and says so in a
    /// notification. Returns whether it was refused.
    pub(super) fn refuse_save_while_unreadable(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(reason) = self.data_write_refusal() else {
            return false;
        };
        let title = copy::guard_for(self.workspace.locale()).refused_title;
        self.toast(Tone::Danger, title, Some(reason), cx);
        cx.notify();
        true
    }

    /// Reads the files that could not be read again. A file that reads now lifts the
    /// refusal; the ones that were read are left as the window holds them, so an edit
    /// waiting to be written is not lost.
    pub(super) fn retry_data_reads(&mut self, cx: &mut Context<Self>) {
        let failed: Vec<&'static str> = self
            .unreadable_data()
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        for key in &failed {
            match *key {
                "hosts" => self.reload_hosts(cx),
                "groups" => self.restore_groups(),
                "forwards" => self.reload_forwards(),
                "snippets" => self.reload_unreadable_snippets(),
                _ => {}
            }
        }
        let locale = self.workspace.locale();
        let strings = copy::guard_for(locale);
        let still: Vec<&str> = self
            .unreadable_data()
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        if still.is_empty() {
            if !failed.is_empty() {
                self.toast(Tone::Positive, strings.retry_ok, None, cx);
            }
        } else {
            self.toast(
                Tone::Warning,
                copy::fill(
                    strings.retry_still,
                    &[("list", &copy::dataset_list(&still, locale))],
                ),
                None,
                cx,
            );
        }
        cx.notify();
    }

    /// Reads the saved-commands library again, when it could not be read before.
    fn reload_unreadable_snippets(&mut self) {
        if self.snippets.can_write() {
            return;
        }
        self.snippets = SnippetLibrary::load(self.snippets.store().clone());
        // A writer that replaces the files may be running; the library waits for it
        // like the one it replaces did.
        if self.data_writes_held() {
            self.snippets.hold_writes();
        }
    }

    /// The banner that says which files could not be read, that saving is paused,
    /// and offers to read them again. `None` while every file was read.
    ///
    /// `selector` names the banner; its button is `"{selector}.retry"`.
    pub(super) fn data_guard_banner(
        &self,
        selector: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let unreadable = self.unreadable_data();
        if unreadable.is_empty() {
            return None;
        }
        let metrics = self.metrics();
        let locale = self.workspace.locale();
        let strings = copy::guard_for(locale);
        let keys: Vec<&str> = unreadable.iter().map(|(key, _)| *key).collect();
        let summary = copy::fill(
            strings.banner,
            &[("list", &copy::dataset_list(&keys, locale))],
        );
        let reasons = unreadable.iter().map(|(key, reason)| {
            div()
                .w_full()
                .min_w_0()
                .whitespace_normal()
                .text_size(metrics.caption_size())
                .text_color(theme::swatch(palette::TEXT_SECONDARY))
                .child(SharedString::from(copy::fill(
                    strings.reason_line,
                    &[
                        ("name", &copy::dataset_name(key, locale)),
                        ("reason", reason.trim()),
                    ],
                )))
        });
        let retry = SharedString::from(format!("{selector}.retry"));
        let retry_selector = retry.to_string();
        Some(
            components::banner(Tone::Danger, metrics)
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(metrics.scale(spacing::TIGHT))
                .debug_selector(move || selector.to_owned())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(metrics.scale(spacing::TIGHT))
                        .whitespace_normal()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(summary))
                        .children(reasons),
                )
                .child(
                    components::compact_button(strings.retry, Variant::Secondary, metrics)
                        .id(retry)
                        .debug_selector(move || retry_selector.clone())
                        .on_click(cx.listener(|view, _event, _window, cx| {
                            view.retry_data_reads(cx);
                        })),
                ),
        )
    }

    /// Whether a save of hosts, groups or forwards would be refused now, for tests.
    #[cfg(test)]
    #[must_use]
    pub fn data_write_refused_for_test(&self) -> Option<String> {
        self.data_write_refusal()
    }
}
