//! A review follows its exact public records through authentication, the
//! background vault write and the local file update. New keys stay untouched.

use super::*;

impl Review {
    pub(in super::super) fn success(&self, strings: &SecurityStrings) -> String {
        if let [row] = &*self.0 {
            copy::fill(
                strings.trust_deleted_note,
                &[(
                    "server",
                    &format!("{} ({})", row.server, row.entry.algorithm()),
                )],
            )
        } else {
            copy::fill(
                strings.trust_batch_deleted,
                &[("count", &self.0.len().to_string())],
            )
        }
    }

    /// Also checks that a previously absent copy hasn't appeared in this store.
    fn matches(&self, book: &HostTrust, vault: bool) -> bool {
        let by_address: std::collections::HashMap<_, _> = book
            .entries()
            .iter()
            .map(|entry| ((entry.host(), entry.port(), entry.algorithm()), entry))
            .collect();
        self.0.iter().all(|row| {
            let expected = if vault {
                row.from_vault.then_some(&row.entry)
            } else {
                row.local()
            };
            by_address
                .get(&(row.entry.host(), row.entry.port(), row.entry.algorithm()))
                .copied()
                == expected
        })
    }

    fn vault_change(&self, content: &mut VaultContent) -> SecurityChange {
        if !self.matches(content.trust(), true) {
            return SecurityChange::ReadOnly(SecurityReport::TrustChanged);
        }
        let report = SecurityReport::TrustRemoved(self.clone());
        if !self.0.iter().any(|row| row.from_vault) {
            return SecurityChange::ReadOnly(report);
        }
        let mut next = content.trust().clone();
        if !next.forget_reviewed(
            self.0
                .iter()
                .filter(|row| row.from_vault)
                .map(|row| &row.entry),
        ) {
            return SecurityChange::ReadOnly(SecurityReport::TrustChanged);
        }
        content.set_trust(next);
        SecurityChange::Save {
            report,
            records: Vec::new(),
        }
    }
}

impl ShelluneView {
    fn trust_expired(&mut self, cx: &mut Context<Self>) {
        self.security.trust.clear_selection();
        self.security_close_dialog(cx);
        self.security_set_notice(
            Tone::Warning,
            self.security_strings().trust_changed.to_owned(),
            cx,
        );
    }

    fn trust_removal_error(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(slot) = self.security_refusal_slot() {
            *slot = Some(message);
            cx.notify();
        } else {
            self.security_set_notice(Tone::Danger, message, cx);
        }
    }

    pub(super) fn review_trust(&mut self, single: Option<Arc<Row>>, cx: &mut Context<Self>) {
        if self.trust_actions_busy() {
            return;
        }
        let entries = match single {
            Some(row) => Arc::from([row]),
            None => self.security.trust.selected.values().cloned().collect(),
        };
        let review = Review(entries);
        if review.0.is_empty() {
            return;
        }
        if !self.review_matches_window(&review) {
            self.trust_expired(cx);
            return;
        }
        self.security
            .dialog_scroll
            .set_offset(gpui::point(px(0.), px(0.)));
        self.security.dialog = Some(SecurityDialog::DeleteTrust {
            review,
            scroll: gpui::UniformListScrollHandle::default(),
            refusal: None,
        });
        cx.notify();
    }

    fn review_matches_window(&self, review: &Review) -> bool {
        let index = self.trust_index();
        review.0.iter().all(|row| {
            index
                .binary_search_by(|current| current.address.cmp(&row.address))
                .is_ok_and(|i| index[i] == *row)
        })
    }

    pub(in super::super) fn security_forget_trust_entries_gated(
        &mut self,
        review: Review,
        cx: &mut Context<Self>,
    ) {
        if self.security_gate_busy() || self.security.busy() {
            return;
        }
        if !self.review_matches_window(&review) {
            self.trust_expired(cx);
            return;
        }
        if self.security.lock.locked
            || (self.security.lock.engaged() && self.security.lock.verifies_every_operation())
        {
            self.security_close_dialog(cx);
            if self.security_begin(
                vec![SecurityPending::DeleteTrustEntries(review.clone())],
                cx,
            ) {
                return;
            }
        }
        self.security_forget_trust_entries_now(review, cx);
    }

    /// A second window can persist a local change before this one receives
    /// its notification. Never overwrite unrelated keys from that window.
    fn refresh_trust_for_removal(&mut self, review: &Review) -> Result<bool, String> {
        if !self.sync_slot_busy() {
            let latest = self.trust.load().map_err(|error| error.to_string())?;
            if latest != self.trust_book {
                self.adopt_trust(Ok(latest));
            }
        }
        Ok(review.matches(&self.trust_book, false))
    }

    pub(in super::super) fn security_forget_trust_entries_now(
        &mut self,
        review: Review,
        cx: &mut Context<Self>,
    ) {
        let strings = self.security_strings();
        if self.security.busy() || self.security.lock.locked {
            self.trust_removal_error(strings.lock_busy.to_owned(), cx);
            return;
        }
        match self.refresh_trust_for_removal(&review) {
            Err(error) => {
                self.trust_removal_error(format!("{} · {error}", strings.trust_write_failed), cx);
                return;
            }
            Ok(true) if self.review_matches_window(&review) => {}
            _ => {
                self.trust_expired(cx);
                return;
            }
        }
        if self.security.content.is_some() || VaultStore::at(self.store.root()).exists() {
            // Reopen and validate the vault first. If it refuses the write,
            // local fallback records must remain available.
            self.security_run(
                Box::new(move |content, _, _| Ok(review.vault_change(content))),
                cx,
            );
        } else if self.finish_local_trust_removal(&review, cx) {
            self.security_close_dialog(cx);
            self.security_set_notice(Tone::Positive, review.success(strings), cx);
        }
    }

    pub(in super::super) fn finish_local_trust_removal(
        &mut self,
        review: &Review,
        cx: &mut Context<Self>,
    ) -> bool {
        let strings = self.security_strings();
        let vault_written = review.0.iter().any(|row| row.from_vault);
        let failure = if vault_written {
            strings.trust_partial
        } else {
            strings.trust_write_failed
        };
        let saved = self.refresh_trust_for_removal(review).and_then(|matches| {
            if !matches {
                return Err(strings.trust_changed.to_owned());
            }
            if !review.0.iter().any(|row| row.local().is_some()) {
                return Ok(());
            }
            let mut next = self.trust_book.clone();
            if !next.forget_reviewed(review.0.iter().filter_map(|row| row.local())) {
                return Err(strings.trust_changed.to_owned());
            }
            let previous = std::mem::replace(&mut self.trust_book, next);
            if let Err(error) = self.write_trust_file() {
                self.trust_book = previous;
                return Err(error.to_string());
            }
            Ok(())
        });
        if let Err(error) = saved {
            self.trust_removal_error(format!("{failure} · {error}"), cx);
            return false;
        }
        for row in review.0.iter() {
            self.security.trust.selected.remove(&row.address);
        }
        self.note_data_changed(cx);
        true
    }
}
