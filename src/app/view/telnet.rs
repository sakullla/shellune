//! The window's side of a Telnet session (R6): the clear-text question asked once per
//! host, the start of a session (directly, through the host's proxy, or through SSH
//! jump hosts), the poll that turns an attempt into a terminal, and the chip that
//! keeps saying a session is not encrypted.

use gpui::prelude::*;
use gpui::{Context, Div, FocusHandle, KeyDownEvent, SharedString, Window, div};
use shellune_core::{
    ConnectionRecord, EventTag, HostId, PaneId, PaneTarget, Session, SessionFailure, SessionId,
    SessionKind, TelnetConfig,
};
use shellune_terminal::GridSize;

use super::proxy_form::StopKey;
use super::security::SecurityPending;
use super::{ShelluneView, shell};
use crate::app::components::{self, Variant};
use crate::app::copy;
use crate::app::icons::Icon;
use crate::app::remote::{self, ChainDraft};
use crate::app::telnet::{AttemptOutcome, LinkEvent, TelnetAttempt, encrypted_route, jump_chain};
use crate::app::terminal::{SourceEvent, TerminalPane};
use crate::app::text_field::TabStop;
use crate::app::theme::{self, Tone, palette, spacing};

/// How often a Telnet attempt on its way is looked at.
const TELNET_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

/// One Telnet connection on its way, with the session generation it belongs to.
pub(crate) struct PendingTelnet {
    session: SessionId,
    generation: u32,
    attempt: TelnetAttempt,
}

impl PendingTelnet {
    /// The session the attempt belongs to.
    pub(crate) fn session(&self) -> SessionId {
        self.session
    }
}

/// One clear-text question waiting for its answer: the host it is about, and the
/// waiting pane a restored layout placed for it, when the question came from one.
///
/// The window keeps them in a queue and shows the first: a restored layout with
/// several unconfirmed Telnet panes asks about each host once, and the panes of a
/// host all go on (or all stay waiting) with the one answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TelnetQuestion {
    host: HostId,
    pane: Option<PaneId>,
}

impl ShelluneView {
    /// The saved Telnet record of a session, when the session is one and the record
    /// is still saved.
    fn telnet_record_of(&self, session: SessionId) -> Option<TelnetConfig> {
        let host = match self.workspace.session(session)?.kind() {
            SessionKind::Telnet { host } => *host,
            _ => return None,
        };
        match self.book.connection(host)? {
            ConnectionRecord::Telnet(config) => Some(config),
            _ => None,
        }
    }

    /// Opens a saved Telnet record in a tab of its own (R6).
    ///
    /// The first connection to a host asks once whether to connect without
    /// encryption; the answer is kept on the record.
    pub(super) fn open_telnet_connection(&mut self, id: HostId, cx: &mut Context<Self>) {
        self.open_telnet(id, None, false, cx);
    }

    /// Starts a waiting Telnet pane of a restored or split layout (R6).
    pub(super) fn open_telnet_leaf(&mut self, pane: PaneId, host: HostId, cx: &mut Context<Self>) {
        self.open_telnet(host, Some(pane), false, cx);
    }

    /// Opens one Telnet connection; `answered` is set when the clear-text question
    /// was answered for this connection although the answer could not be kept.
    fn open_telnet(
        &mut self,
        id: HostId,
        pane: Option<PaneId>,
        answered: bool,
        cx: &mut Context<Self>,
    ) {
        self.security_reset_reveal();
        let Some(ConnectionRecord::Telnet(config)) = self.book.connection(id) else {
            cx.notify();
            return;
        };
        if !config.plaintext_confirmed() && !answered {
            let question = TelnetQuestion { host: id, pane };
            if !self.telnet_confirm.contains(&question) {
                self.telnet_confirm.push(question);
            }
            cx.notify();
            return;
        }
        match pane {
            Some(pane) => self.workspace.arm_adopt(pane),
            // A connection from the list is its own tab, exactly as a new shell is.
            None => self.workspace.clear_armed(),
        }
        let session = self.workspace.register_session_not_started(
            SessionKind::Telnet { host: id },
            config.name(),
            PaneTarget::telnet(id),
        );
        self.start_telnet_session(session.id(), cx);
    }

    /// The questions about the host the clear-text question on screen asks about,
    /// taken off the queue: one answer is the answer for every pane of that host.
    fn take_telnet_questions(&mut self) -> Vec<TelnetQuestion> {
        let Some(host) = self.telnet_confirm.first().map(|question| question.host) else {
            return Vec::new();
        };
        let (answered, waiting): (Vec<_>, Vec<_>) = self
            .telnet_confirm
            .drain(..)
            .partition(|question| question.host == host);
        self.telnet_confirm = waiting;
        answered
    }

    /// The answer "connect anyway" to the clear-text question: the record keeps it,
    /// and every connection that asked about the host goes on.
    pub(super) fn confirm_telnet_plaintext(&mut self, cx: &mut Context<Self>) {
        let questions = self.take_telnet_questions();
        let Some(host) = questions.first().map(|question| question.host) else {
            return;
        };
        let mut kept = false;
        if let Some(ConnectionRecord::Telnet(mut config)) = self.book.connection(host) {
            config.set_plaintext_confirmed(true);
            let mut next = self.book.clone();
            if next
                .update_connection(ConnectionRecord::Telnet(config), host)
                .is_ok()
                && self.write_hosts_file(&next).is_ok()
            {
                self.book = next;
                self.note_data_changed(cx);
                kept = true;
            }
        }
        // A book that cannot be written now still lets these connections go on: the
        // question was answered for them. Nothing is changed in memory, so a later
        // write does not keep an answer that was never saved, and the question is
        // asked again next time.
        for question in questions {
            self.open_telnet(question.host, question.pane, !kept, cx);
        }
        cx.notify();
    }

    /// The answer "cancel" to the clear-text question: nothing is connected to that
    /// host, and the next host's question, if any, comes up.
    pub(super) fn cancel_telnet_plaintext(&mut self, cx: &mut Context<Self>) {
        self.take_telnet_questions();
        cx.notify();
    }

    /// Whether a clear-text question is waiting for an answer.
    pub(super) fn telnet_question_open(&self) -> bool {
        !self.telnet_confirm.is_empty()
    }

    /// Whether the clear-text question is the dialog the keys are meant for: no
    /// question, dialog, menu or picker that is drawn above it is open.
    ///
    /// A paste confirmation is drawn above it too; it needs the app to be read, so
    /// the callers that route keys look at it first.
    pub(super) fn telnet_question_is_topmost(&self) -> bool {
        self.telnet_question_open() && !self.layer_above_telnet_open()
    }

    /// Whether a layer the window draws above the clear-text question is open, in
    /// the order the window draws them, from the question up (R6). Enter and Escape
    /// belong to that layer: an automatic sync that opens its conflict question over
    /// the clear-text question must not have its Enter spent on "connect anyway".
    pub(super) fn layer_above_telnet_open(&self) -> bool {
        self.backup.is_some()
            || self.security_dialog_open()
            || self.sync_dialog_open()
            || self.update_confirm_open()
            || self.custom_shell_open
            || self.shell_menu_open
            || self.files_menu.is_some()
            || self.host_menu.is_some()
            || self.home_menu.is_some()
            || self.tab_menu.is_some()
            || self.tab_rename.is_some()
            || self.tab_list_open
            || self.broadcast_picker_open()
            || self.session_menu.is_some()
            || self.session_more.is_some()
            || self.security_popover_open
            || (self.mcp.status_popover_open && self.mcp_topbar_visible())
            || self.palette.is_some()
            || self.key_capture.is_some()
            || (self.closing_app && (self.transfers.any_active() || self.forwards.any_active()))
            || self
                .closing
                .is_some_and(|id| self.close_needs_confirmation(id))
    }

    /// Escape while the clear-text question waits: the topmost layer drawn above it
    /// closes first, in the order the window draws them, top down; with none open
    /// the question itself is cancelled (R6). The questions about closing, the paste
    /// question and the palette are answered before this is reached.
    pub(super) fn dismiss_telnet_question_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_capture.is_some() {
            self.keys_capture_cancel(cx);
        } else if self.mcp.status_popover_open && self.mcp_topbar_visible() {
            self.close_mcp_status_popover(cx);
        } else if self.security_popover_open {
            self.security_popover_open = false;
            cx.notify();
        } else if self.session_more.is_some() {
            self.close_session_more(window, cx);
        } else if self.session_menu.is_some() {
            self.close_session_menu(window, cx);
        } else if self.broadcast_picker_open() {
            self.close_broadcast_picker(window, cx);
        } else if self.tab_list_open {
            self.close_tab_list(window, cx);
        } else if self.tab_rename.is_some() {
            self.close_tab_rename(window, cx);
        } else if self.tab_menu.is_some() {
            self.close_tab_menu(window, cx);
        } else if self.home_menu.is_some() {
            self.close_home_menu(cx);
        } else if self.host_menu.is_some() {
            self.close_host_menu(window, cx);
        } else if self.files_menu.is_some() {
            self.close_files_menu(cx);
        } else if self.shell_menu_open {
            self.close_shell_menu(cx);
        } else if self.custom_shell_open {
            self.close_custom_shell(window, cx);
        } else if self.update_confirm_open() {
            self.cancel_update_confirm(cx);
        } else if self.sync_dialog_open() {
            self.resolve_sync_conflict(shellune_sync::Resolution::Cancel, cx);
        } else if self.security_dialog_open() {
            self.security_close_dialog(cx);
        } else if self.backup.is_some() {
            self.close_backup(cx);
        } else {
            self.cancel_telnet_plaintext(cx);
        }
    }

    /// The host the clear-text question on screen is about, for the tests.
    #[cfg(test)]
    pub fn telnet_question_for_test(&self) -> Option<HostId> {
        self.telnet_confirm.first().map(|question| question.host)
    }

    /// Starts the saved Telnet connection of one session (R6).
    ///
    /// A record whose route needs the vault - the proxy's password, or a jump host
    /// whose sign-in the vault holds - waits for the vault first; cancelling that
    /// leaves nothing dialled.
    pub(super) fn start_telnet_session(&mut self, session: SessionId, cx: &mut Context<Self>) {
        self.security_reset_reveal();
        let Some(config) = self.telnet_record_of(session) else {
            let reason = self.strings().session_reconnect_missing_host.to_owned();
            self.refuse_telnet(session, reason, cx);
            return;
        };
        let locale = self.workspace.locale();
        let strings = copy::telnet_for(locale);
        let jumps = jump_chain(&config, self.book.hosts());
        if !config.jumps().is_empty() && jumps.is_none() {
            self.refuse_telnet(session, strings.jump_missing.to_owned(), cx);
            return;
        }
        // The chain is planned before anything is read, so the vault question covers
        // every hop that is really dialled - the record's jump hosts and the hosts
        // they are reached through - and the proxy that is really used.
        let draft = match &jumps {
            None => None,
            Some((hosts, target)) => match self.telnet_chain_draft(hosts, *target) {
                Ok(draft) => Some(draft),
                Err(reason) => {
                    self.fail_telnet_start(session, reason, cx);
                    return;
                }
            },
        };
        // The vault is waited for when the route reads anything from it.
        let needs_vault = match &draft {
            None => config
                .proxy()
                .and_then(shellune_core::ProxyConfig::credential_id)
                .is_some(),
            Some(draft) => {
                draft.proxy_credential().is_some()
                    || draft
                        .order()
                        .iter()
                        .filter_map(|id| draft.host(*id))
                        .any(|host| {
                            host.credential_id().is_some()
                                || host.managed_key_id().is_some()
                                || host.remembers_secret()
                        })
            }
        };
        if needs_vault
            && !self.vault_content_ready()
            && !self.security.operation_granted
            && self.security_begin(vec![SecurityPending::Telnet(session)], cx)
        {
            self.workspace.session_starting(session);
            self.show_terminal_start(session, cx);
            return;
        }
        self.security.operation_granted = false;
        self.security_clear_session_failure(session);
        let hops = jumps.map(|(hosts, _)| hosts).unwrap_or_default();
        let attempt = match draft {
            None => {
                let size = shellune_telnet::PtySize::new(100, 30);
                let mut request = shellune_telnet::ConnectRequest::new(
                    config.address(),
                    config.port().get(),
                    size,
                );
                if let Some(proxy) = config.proxy() {
                    let secret = match proxy.credential_id() {
                        Some(credential) => {
                            let held = self
                                .security
                                .content()
                                .and_then(|vault| vault.credential(credential))
                                .and_then(|record| record.secret())
                                .cloned();
                            if held.is_none() {
                                let reason =
                                    copy::proxy_for(locale).credential_unavailable.to_owned();
                                self.fail_telnet_start(session, reason, cx);
                                return;
                            }
                            held
                        }
                        None => None,
                    };
                    request = request.with_proxy(proxy.clone(), secret);
                }
                TelnetAttempt::direct(&config, request, locale)
            }
            Some(draft) => match self.telnet_chain(draft, cx) {
                Ok(chain) => TelnetAttempt::through_chain(
                    &config,
                    chain,
                    &hops,
                    shellune_telnet::PtySize::new(100, 30),
                    locale,
                ),
                Err(reason) => {
                    self.fail_telnet_start(session, reason, cx);
                    return;
                }
            },
        };
        // The record says the attempt is being made before the socket is opened, so a
        // tab never shows an idle session while a connection is dialling.
        self.workspace.session_starting(session);
        let generation = self
            .workspace
            .session(session)
            .map_or(0, Session::generation);
        self.telnet_attempts
            .retain(|pending| pending.session != session);
        self.telnet_attempts.push(PendingTelnet {
            session,
            generation,
            attempt,
        });
        self.show_terminal_start(session, cx);
        self.watch_telnet(session, cx);
    }

    /// The plan of the SSH chain through a Telnet record's jump hosts: every hop in
    /// the order it is dialled, and the proxy the first dial leaves through.
    fn telnet_chain_draft(
        &self,
        hosts: &[shellune_core::HostConfig],
        target: HostId,
    ) -> Result<ChainDraft, String> {
        let strings = copy::telnet_for(self.workspace.locale());
        let Some(target_host) = hosts.iter().find(|host| host.id() == target).cloned() else {
            return Err(strings.jump_missing.to_owned());
        };
        let draft = ChainDraft::prepare(hosts, &target_host)
            .with_connection_defaults(self.connection_defaults())
            .with_security_profile(self.ssh_security_profile());
        if let Some(fault) = draft.fault() {
            return Err(fault.to_owned());
        }
        Ok(draft)
    }

    /// The SSH chain through a Telnet record's jump hosts, dialled without a shell.
    ///
    /// Every hop signs in with what it already has - an agent, a key, a password the
    /// vault remembers - because a Telnet connection has no form to ask in.
    fn telnet_chain(
        &mut self,
        mut draft: ChainDraft,
        cx: &mut Context<Self>,
    ) -> Result<shellune_ssh::ChainSession, String> {
        let strings = copy::telnet_for(self.workspace.locale());
        let trust = self.effective_trust();
        for id in draft.order().to_vec() {
            let Some(host) = draft.host(id).cloned() else {
                return Err(strings.jump_missing.to_owned());
            };
            let secret = self.saved_secret(&host, cx)?;
            let Some(auth) = remote::stored_auth(&host, secret.as_ref(), self.security.content())
            else {
                return Err(strings.jump_needs_sign_in.replace("{name}", host.name()));
            };
            let known = remote::known_host_key(&trust, &host);
            if matches!(known, shellune_ssh::KnownHostKey::Unknown) {
                return Err(strings.jump_untrusted.replace("{name}", host.name()));
            }
            let profile = host.effective_security_profile(self.ssh_security_profile());
            draft.push_auth(
                shellune_ssh::HopAuth::new(id, auth, known)
                    .with_known_keys(remote::known_host_keys(&trust, &host))
                    .with_security_profile(profile),
            );
        }
        if let Some(credential) = draft.proxy_credential() {
            let secret = self
                .security
                .content()
                .and_then(|vault| vault.credential(credential))
                .and_then(|record| record.secret())
                .cloned();
            match secret {
                Some(secret) => draft.set_proxy_secret(secret),
                None => {
                    return Err(copy::proxy_for(self.workspace.locale())
                        .credential_unavailable
                        .to_owned());
                }
            }
        }
        let Some(request) = draft.into_request(shellune_ssh::PtySize::new(100, 30)) else {
            return Err(strings.jump_missing.to_owned());
        };
        Ok(shellune_ssh::ChainSession::connect(request.without_shell()))
    }

    /// Records that a Telnet session cannot be started at all, and why: another
    /// attempt cannot bring back a record that is gone, so none is offered.
    fn refuse_telnet(&mut self, session: SessionId, reason: String, cx: &mut Context<Self>) {
        self.workspace
            .session_failed(session, SessionFailure::ReconnectUnavailable { reason });
        cx.notify();
    }

    /// Records that one Telnet attempt failed before it had a terminal.
    ///
    /// The tab keeps the reason and offers another attempt; an automatic reconnect
    /// that was waiting for this attempt counts it and goes on or stops.
    fn fail_telnet_start(&mut self, session: SessionId, reason: String, cx: &mut Context<Self>) {
        self.workspace.session_starting(session);
        let failure = SessionFailure::ConnectionFailed { reason };
        self.workspace.session_failed(session, failure.clone());
        if self.auto_reconnects.contains_key(&session) {
            self.on_auto_reconnect_attempt_failed(session, &failure, cx);
        }
        cx.notify();
    }

    /// Polls one attempt until it becomes a terminal or fails.
    fn watch_telnet(&mut self, session: SessionId, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TELNET_POLL_INTERVAL).await;
                match this.update(cx, |view, cx| view.poll_telnet(session, cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Applies what one attempt reported; returns whether to keep watching.
    pub(super) fn poll_telnet(&mut self, session: SessionId, cx: &mut Context<Self>) -> bool {
        let Some(index) = self
            .telnet_attempts
            .iter()
            .position(|pending| pending.session == session)
        else {
            return false;
        };
        let generation = self.telnet_attempts[index].generation;
        let tag = EventTag::new(session, generation);
        if !self.workspace.session_accepts_event(tag) {
            // The tab was closed or restarted: what this attempt opened goes with it.
            self.telnet_attempts.remove(index);
            return false;
        }
        match self.telnet_attempts[index].attempt.poll() {
            AttemptOutcome::Pending => true,
            AttemptOutcome::Failed(reason) => {
                self.telnet_attempts.remove(index);
                self.fail_telnet_start(session, reason, cx);
                false
            }
            AttemptOutcome::Connected(link, first) => {
                let pending = self.telnet_attempts.remove(index);
                let target = pending.attempt.target().to_owned();
                self.attach_telnet(tag, *link, target, first, cx);
                false
            }
        }
    }

    /// Drives every Telnet attempt once, for the tests: GPUI's test executor does not
    /// fire the poll timer on its own.
    #[cfg(test)]
    pub fn poll_telnet_for_test(&mut self, cx: &mut Context<Self>) {
        let sessions: Vec<SessionId> = self
            .telnet_attempts
            .iter()
            .map(|pending| pending.session)
            .collect();
        for session in sessions {
            self.poll_telnet(session, cx);
        }
    }

    /// Whether a Telnet attempt is on its way for `session`, for the tests.
    #[cfg(test)]
    pub fn telnet_attempt_pending_for_test(&self, session: SessionId) -> bool {
        self.telnet_attempts
            .iter()
            .any(|pending| pending.session == session)
    }

    /// Puts the open Telnet stream in a terminal pane and shows it.
    fn attach_telnet(
        &mut self,
        tag: EventTag,
        link: crate::app::telnet::TelnetLink,
        target: String,
        first: Vec<LinkEvent>,
        cx: &mut Context<Self>,
    ) {
        let session = tag.session;
        let terminal_appearance = self.terminal_appearance_now(cx);
        let mode = self.workspace.layout().session_mode(session);
        let pane = cx.new(|pane_cx| {
            let mut pane = TerminalPane::start_telnet(
                link,
                tag,
                target,
                GridSize::initial(),
                self.workspace.local_font_size(),
                terminal_appearance,
                self.workspace.locale(),
                pane_cx,
            );
            pane.apply_presentation(mode);
            pane
        });
        let events: Vec<SourceEvent> = first
            .into_iter()
            .map(|event| match event {
                LinkEvent::Data(bytes) => SourceEvent::Data(bytes),
                LinkEvent::Exited => SourceEvent::Exited(shellune_terminal::ExitReport::Clean),
                LinkEvent::Lost(reason) => SourceEvent::Lost(reason),
            })
            .collect();
        if self.workspace.session_connected(session)
            && let Some(host) =
                self.workspace
                    .session(session)
                    .and_then(|session| match session.kind() {
                        SessionKind::Telnet { host } => Some(*host),
                        _ => None,
                    })
            && self.book.contains_connection(host)
        {
            self.record_host_connection(host, remote::now_unix(), cx);
        }
        self.workspace.clear_session_failure();
        // A reconnect that succeeded ends its countdown.
        self.auto_reconnects.remove(&session);
        let focus = self.terminal_start_focused(session);
        self.attach_pane(tag, pane.clone(), focus, cx);
        pane.update(cx, |pane, cx| {
            pane.adopt_events(tag, events, cx);
        });
        self.checkpoint_layout();
        cx.notify();
    }

    /// A key on the Telnet form's chosen jump hosts: the arrows point at a hop, Enter,
    /// Space or Delete takes it out, Tab leaves (R6).
    pub(super) fn telnet_jump_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self
            .hosts
            .protocol_draft()
            .map_or(0, |draft| draft.jumps().len());
        let at = self
            .telnet_jump_cursor
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        let remove = matches!(event.keystroke.key.as_str(), "delete" | "backspace")
            && !event.keystroke.modifiers.modified();
        let key = if remove {
            Some(StopKey::Choose)
        } else {
            StopKey::of(event)
        };
        let Some(key) = key else {
            return;
        };
        cx.stop_propagation();
        match key {
            StopKey::Tab { back } => {
                let handle = self.telnet_jump_list_focus.clone();
                self.leave_telnet_jump_stop(&handle, back, window, cx);
            }
            StopKey::Choose => {
                if let Some(draft) = self.hosts.protocol_draft_mut()
                    && draft.remove_jump(at)
                {
                    self.mark_host_draft_dirty();
                }
                let left = count.saturating_sub(1);
                if left == 0 {
                    // The list is gone: the keyboard moves on to the hosts to add.
                    self.telnet_jump_cursor = None;
                    window.focus(&self.telnet_jump_add_focus);
                } else {
                    self.telnet_jump_cursor = Some(at.min(left - 1));
                }
                cx.notify();
            }
            moving => {
                self.telnet_jump_cursor = Some(moving.moved(at, count));
                cx.notify();
            }
        }
    }

    /// A key on the saved SSH hosts the Telnet form can add as jumps: the arrows point
    /// at one, Enter or Space adds it at the end of the chain, Tab leaves (R6).
    pub(super) fn telnet_jump_add_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = StopKey::of(event) else {
            return;
        };
        cx.stop_propagation();
        let candidates = self
            .hosts
            .protocol_draft()
            .map(|draft| draft.jump_candidates(self.book.hosts()))
            .unwrap_or_default();
        let at = self
            .telnet_jump_add_cursor
            .unwrap_or(0)
            .min(candidates.len().saturating_sub(1));
        match key {
            StopKey::Tab { back } => {
                let handle = self.telnet_jump_add_focus.clone();
                self.leave_telnet_jump_stop(&handle, back, window, cx);
            }
            StopKey::Choose => {
                if let Some(id) = candidates.get(at).copied()
                    && let Some(draft) = self.hosts.protocol_draft_mut()
                    && draft.add_jump(id)
                {
                    self.mark_host_draft_dirty();
                }
                let left = candidates.len().saturating_sub(1);
                if left == 0 {
                    // Every host is in the chain: the keyboard goes to the chain.
                    self.telnet_jump_add_cursor = None;
                    window.focus(&self.telnet_jump_list_focus);
                } else {
                    self.telnet_jump_add_cursor = Some(at.min(left - 1));
                }
                cx.notify();
            }
            moving => {
                self.telnet_jump_add_cursor = Some(moving.moved(at, candidates.len()));
                cx.notify();
            }
        }
    }

    /// Moves the keyboard from a jump host stop to the form's next or previous stop.
    fn leave_telnet_jump_stop(
        &mut self,
        handle: &FocusHandle,
        back: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stops = self.protocol_dialog_tab_stops();
        if let Some(index) = stops.iter().position(|stop| stop.is_control(handle)) {
            TabStop::step(&stops, index, back, window, cx);
        }
        self.telnet_jump_cursor = None;
        self.telnet_jump_add_cursor = None;
        cx.notify();
    }

    /// Which jump host stop of the Telnet form holds the keyboard - the chosen hops
    /// `list` or the hosts to add `add` - for the tests.
    #[cfg(test)]
    pub(crate) fn focused_telnet_jump_stop_for_test(
        &self,
        window: &Window,
    ) -> Option<&'static str> {
        if self.telnet_jump_list_focus.is_focused(window) {
            Some("list")
        } else if self.telnet_jump_add_focus.is_focused(window) {
            Some("add")
        } else {
            None
        }
    }

    /// Whether a session is a Telnet session that crosses the network as plain text:
    /// one dialled directly or through a proxy, not through SSH jump hosts (R6).
    pub(super) fn telnet_unencrypted(&self, session: &Session) -> bool {
        let SessionKind::Telnet { host } = session.kind() else {
            return false;
        };
        match self.book.connection(*host) {
            Some(ConnectionRecord::Telnet(config)) => !encrypted_route(&config),
            _ => true,
        }
    }

    /// The chip the session bar of a plain-text Telnet session keeps (R6).
    pub(super) fn telnet_unencrypted_chip(&self, session: &Session) -> Option<gpui::AnyElement> {
        if !self.telnet_unencrypted(session) {
            return None;
        }
        let strings = copy::telnet_for(self.workspace.locale());
        Some(
            div()
                .id("session.telnet.unencrypted")
                .debug_selector(|| "session.telnet.unencrypted".to_owned())
                .flex_none()
                .tooltip(components::tooltip(strings.unencrypted_tip))
                .child(components::chip(
                    SharedString::from(strings.unencrypted),
                    Tone::Warning,
                    self.metrics(),
                ))
                .into_any_element(),
        )
    }

    /// The clear-text question asked before the first connection to a Telnet host.
    pub(super) fn telnet_confirm_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let question = *self.telnet_confirm.first()?;
        let Some(ConnectionRecord::Telnet(config)) = self.book.connection(question.host) else {
            return None;
        };
        let metrics = self.metrics();
        let strings = copy::telnet_for(self.workspace.locale());
        let (header, subtitle) = self.modal_header_lead(
            Some(components::modal_icon(
                Icon::Lock,
                Some(Tone::Warning),
                metrics,
            )),
            strings.confirm_title.to_owned(),
            None,
            None,
            "telnet.confirm.close",
            cx,
            |this, cx| this.cancel_telnet_plaintext(cx),
        );
        let body_text = if encrypted_route(&config) {
            strings.confirm_body_jumps
        } else {
            strings.confirm_body
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(metrics.scale(spacing::TIGHT))
            .px(metrics.scale(spacing::LOOSE))
            .pt(metrics.scale(spacing::TIGHT))
            .pb(metrics.scale(spacing::BASE))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.body_size())
                    .font_weight(metrics.medium_weight())
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .debug_selector(|| "telnet.confirm.target".to_owned())
                    .child(SharedString::from(format!(
                        "{} ({})",
                        config.name(),
                        config.target()
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .whitespace_normal()
                    .text_size(metrics.label_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "telnet.confirm.body".to_owned())
                    .child(body_text),
            )
            .into_any_element();
        let footer = components::modal_footer(metrics)
            .child(
                self.text_button(
                    SharedString::from("telnet.confirm.cancel"),
                    self.strings().host_cancel,
                    Variant::Ghost,
                    cx,
                    |view, cx| view.cancel_telnet_plaintext(cx),
                )
                .h(metrics.control_height()),
            )
            .child(
                self.text_button(
                    SharedString::from("telnet.confirm.connect"),
                    strings.confirm_connect,
                    Variant::Primary,
                    cx,
                    |view, cx| view.confirm_telnet_plaintext(cx),
                )
                .h(metrics.control_height()),
            );
        Some(self.modal(
            window,
            "telnet.confirm",
            460.0,
            shell::ModalContent {
                header,
                subtitle,
                body,
                footer: Some(footer),
            },
        ))
    }
}
