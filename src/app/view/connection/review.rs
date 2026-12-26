//! Replacement deliberately forgets just one verified old key. A new key
//! still goes through the normal, independent server identity prompt.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IdentityReview {
    target: (Option<SessionId>, HostId),
    pub(super) change: remote::IdentityChange,
}

impl ShelluneView {
    pub(super) fn begin_identity_review(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = self.remote.as_mut() {
            panel.clear_form_error();
            panel.review_identity_change(true);
            self.remote_controls.scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    pub(in crate::app::view) fn cancel_identity_review(&mut self, cx: &mut Context<Self>) -> bool {
        if self.showing_connection_form
            && let Some(panel) = self.remote.as_mut()
            && panel.reviewing_identity_change()
        {
            panel.review_identity_change(false);
            cx.notify();
            return true;
        }
        false
    }

    fn current_identity_review(&self) -> Option<IdentityReview> {
        let target = self.current_chain_target()?;
        let change = self
            .remote
            .as_ref()?
            .status()
            .failure()?
            .identity_change()?
            .clone();
        Some(IdentityReview { target, change })
    }

    pub(super) fn replacing_current_identity(&self) -> bool {
        self.trust_replace_retry
            .as_ref()
            .is_some_and(|review| self.current_identity_review().as_ref() == Some(review))
    }

    pub(super) fn confirm_identity_review(&mut self, cx: &mut Context<Self>) {
        if !self.cancel_identity_review(cx) {
            return;
        }
        let Some(review) = self.current_identity_review() else {
            return;
        };
        if self.security_gate_busy() || self.trust_replace_retry.is_some() {
            self.identity_review_error(&review, self.security_strings().lock_busy, cx);
            return;
        }
        let pending = SecurityPending::ReviewIdentity(Box::new(review.clone()));
        if !self.security_begin(vec![pending], cx) {
            self.resume_identity_review(review, cx);
        }
    }

    pub(in crate::app::view) fn identity_review_error(
        &mut self,
        review: &IdentityReview,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        if self.current_identity_review().as_ref() == Some(review)
            && let Some(panel) = self.remote.as_mut()
        {
            panel.set_form_error(reason.to_owned());
            cx.notify();
        } else {
            self.toast(
                Tone::Warning,
                reason,
                Some(review.change.address.clone()),
                cx,
            );
        }
    }

    pub(in crate::app::view) fn resume_identity_review(
        &mut self,
        review: IdentityReview,
        cx: &mut Context<Self>,
    ) {
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        if !self.showing_connection_form || self.current_identity_review().as_ref() != Some(&review)
        {
            self.identity_review_error(&review, wb.remote_review_expired, cx);
            return;
        }
        if self.security_busy() || self.trust_replace_retry.is_some() {
            self.identity_review_error(&review, self.security_strings().lock_busy, cx);
            return;
        }
        // A held file write has no durable result yet and cannot authorize
        // a retry. Wait for sync or restore to release the write gate.
        if self.data_writes_held() {
            self.identity_review_error(&review, wb.remote_wait_for_save, cx);
            return;
        }
        let changed = &review.change;
        let key = self.effective_trust();
        let entry = key.entry_for(&changed.address, changed.port, &changed.algorithm);
        if entry.is_none_or(|entry| entry.fingerprint() != changed.stored) {
            self.identity_review_error(&review, wb.remote_review_expired, cx);
            return;
        }
        // A stale device-local entry must never be silently deleted when a
        // conflicting key has just arrived from another window or a sync.
        if self
            .trust_book
            .entry_for(&changed.address, changed.port, &changed.algorithm)
            .is_some_and(|entry| entry.fingerprint() != changed.stored)
        {
            self.identity_review_error(&review, wb.remote_review_expired, cx);
            return;
        }
        self.trust_replace_retry = Some(review.clone());
        self.forget_reviewed_vault_key(review.change, cx);
    }

    /// The file is touched after a successful vault change. On failure keep
    /// local trust in memory as well as on disk and do not start a connection.
    pub(in crate::app::view) fn settle_trust_replace_retry(
        &mut self,
        saved: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.trust_replace_retry.take() else {
            return;
        };
        let wb = copy::workbench_ux::workbench_ux_for(self.workspace.locale());
        if !saved || self.data_writes_held() {
            self.identity_review_error(&review, wb.remote_replace_failed, cx);
            return;
        }
        let changed = &review.change;
        if let Some(entry) =
            self.trust_book
                .entry_for(&changed.address, changed.port, &changed.algorithm)
        {
            if entry.fingerprint() != changed.stored {
                self.identity_review_error(&review, wb.remote_review_expired, cx);
                return;
            }
            let previous = self.trust_book.clone();
            self.trust_book
                .forget_algorithm(&changed.address, changed.port, &changed.algorithm);
            if self.write_trust_file().is_err() {
                self.trust_book = previous;
                self.identity_review_error(&review, wb.remote_replace_failed, cx);
                return;
            }
        }
        self.note_data_changed(cx);
        if self.showing_connection_form
            && self.current_identity_review().as_ref() == Some(&review)
            && self
                .effective_trust()
                .entry_for(&changed.address, changed.port, &changed.algorithm)
                .is_none()
        {
            self.retry_remote(cx);
        } else {
            self.toast(
                Tone::Warning,
                wb.remote_review_stopped,
                Some(changed.address.clone()),
                cx,
            );
        }
        cx.notify();
    }
}
