//! One-click SSH public key deployment (`ssh-copy-id`) modal & workflow (R6).
//!
//! Opens from the Vault key inspector, Vault key context menu, key rotation result,
//! Host context menu, or Host edit dialog. Connects non-destructively over SFTP
//! (`without_shell()`), deploys the selected Vault public key idempotently via
//! [`shellune_ssh::deploy_public_key`], verifies passwordless authentication with
//! [`shellune_ssh::verify_deployed_key_chain`], and offers one-click auth switching.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{FocusHandle, ScrollHandle};
use shellune_core::{AuthMethod, AuthMethodKind, HostConfig, HostId, KeyId, SecretString};
use shellune_ssh::{
    ChainEvent, ChainRequest, ChainSession, DeployKeyError, DeployKeyOutcome, deploy_public_key,
    verify_deployed_key_chain,
};

use super::*;
use crate::app::remote::{self, ChainDraft};
use crate::app::view::shell::{ModalBehaviour, ModalContent};

const DEPLOY_MODAL_ID: &str = "security.deploy.dialog";
const DEPLOY_MODAL_WIDTH: f32 = 580.0;
const DEPLOY_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DEPLOY_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Per-host progress & outcome inside the one-click public key deployment modal (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeployHostState {
    /// Queued and waiting for its turn.
    Waiting,
    /// Connecting / writing `authorized_keys` / verifying.
    Running,
    /// Public key was appended cleanly.
    Deployed {
        /// Whether post-deploy passwordless verification succeeded.
        verified: bool,
        /// Optional diagnostic note when verification did not pass.
        detail: Option<String>,
    },
    /// Public key was already present in `~/.ssh/authorized_keys` (idempotent no-op).
    AlreadyPresent {
        /// Whether post-deploy passwordless verification succeeded.
        verified: bool,
        /// Optional diagnostic note when verification did not pass.
        detail: Option<String>,
    },
    /// Deployment failed with a public, localized diagnostic message.
    Failed(String),
    /// Deployment was cancelled by the user before completing this host.
    Cancelled,
}

impl DeployHostState {
    /// Whether this host's public key is present AND passed post-deploy verification,
    /// making it safe for one-click authentication switching.
    #[must_use]
    pub(crate) const fn is_verified_success(&self) -> bool {
        matches!(
            self,
            Self::Deployed { verified: true, .. } | Self::AlreadyPresent { verified: true, .. }
        )
    }

    /// Whether the key was written or already present, but post-deploy verification did
    /// not pass.
    #[must_use]
    pub(crate) const fn is_unverified_write(&self) -> bool {
        matches!(
            self,
            Self::Deployed {
                verified: false,
                ..
            } | Self::AlreadyPresent {
                verified: false,
                ..
            }
        )
    }
}

/// Test-only scripted outcome hook so headless UI tests can exercise multi-host status,
/// cancellation, idempotent reporting, verification failure, and auth switching without
/// dialing a real server.
#[cfg(test)]
pub(crate) type DeployTestRunner = Arc<
    dyn Fn(
            HostId,
            &str,
            &AtomicBool,
        ) -> Result<(DeployKeyOutcome, bool, Option<String>), DeployKeyError>
        + Send
        + Sync,
>;

/// Live modal state for one-click SSH public key deployment (R6).
pub(crate) struct DeployKeyModal {
    pub(crate) focus: FocusHandle,
    pub(crate) key_id: Option<KeyId>,
    pub(crate) selected_hosts: BTreeSet<HostId>,
    pub(crate) running: bool,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    task: Option<gpui::Task<()>>,
    pub(crate) results: BTreeMap<HostId, DeployHostState>,
    pub(crate) switched_count: Option<usize>,
    scroll: ScrollHandle,
    pub(crate) error: Option<String>,
}

impl DeployKeyModal {
    pub(crate) fn owns_focus(&self, handle: &FocusHandle) -> bool {
        *handle == self.focus
    }
}

struct DeployHostPlan {
    host_id: HostId,
    connect: Result<ChainRequest, String>,
    verify: Option<ChainRequest>,
}

fn deploy_runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static DEPLOY_RT: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    DEPLOY_RT
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("shellune-key-deploy")
                .build()
                .map_err(|error| format!("could not start SSH deploy runtime: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn localized_deploy_error(error: &DeployKeyError, locale: copy::Locale) -> String {
    let minimal = copy::minimal_ux::minimal_ux_for(locale);
    match error {
        DeployKeyError::AuthFailed { reason } => {
            if reason.is_empty() {
                minimal.deploy_key_err_auth.to_owned()
            } else {
                format!("{}: {reason}", minimal.deploy_key_err_auth)
            }
        }
        DeployKeyError::PermissionDenied { path, .. } => {
            format!("{} ({path})", minimal.deploy_key_err_permission)
        }
        DeployKeyError::ReadOnlyFilesystem { path, .. } => {
            format!("{} ({path})", minimal.deploy_key_err_readonly)
        }
        DeployKeyError::SftpUnavailable { .. } => minimal.deploy_key_err_sftp.to_owned(),
        DeployKeyError::InvalidKey { reason } => {
            format!("{}: {reason}", minimal.deploy_key_err_invalid)
        }
        DeployKeyError::Cancelled => minimal.deploy_key_status_cancelled.to_owned(),
        DeployKeyError::Io { reason } => reason.clone(),
    }
}

async fn run_deploy_on_host(
    plan: DeployHostPlan,
    authorized_key: String,
    cancel: Arc<AtomicBool>,
    locale: copy::Locale,
) -> DeployHostState {
    if cancel.load(Ordering::SeqCst) {
        return DeployHostState::Cancelled;
    }
    let request = match plan.connect {
        Ok(req) => req,
        Err(reason) => return DeployHostState::Failed(reason),
    };

    let mut session = ChainSession::connect(request.without_shell());
    let deadline = Instant::now() + DEPLOY_CONNECT_TIMEOUT;
    let transport = loop {
        if cancel.load(Ordering::SeqCst) {
            session.close();
            return DeployHostState::Cancelled;
        }
        if Instant::now() >= deadline {
            session.close();
            return DeployHostState::Failed(localized_deploy_error(
                &DeployKeyError::Io {
                    reason: "timed out connecting to host".to_owned(),
                },
                locale,
            ));
        }
        let mut connected = false;
        for event in session.drain() {
            match event {
                ChainEvent::Connected { .. } => {
                    connected = true;
                }
                ChainEvent::Failed(failure) => {
                    session.close();
                    let err = DeployKeyError::from_chain_failure(&failure);
                    return match err {
                        DeployKeyError::Cancelled => DeployHostState::Cancelled,
                        other => DeployHostState::Failed(localized_deploy_error(&other, locale)),
                    };
                }
                ChainEvent::AuthChallenge { .. } => {
                    session.close();
                    return DeployHostState::Failed(localized_deploy_error(
                        &DeployKeyError::AuthFailed {
                            reason: "interactive authentication required".to_owned(),
                        },
                        locale,
                    ));
                }
                ChainEvent::HostKeyPrompt { .. } => {
                    session.close();
                    return DeployHostState::Failed(localized_deploy_error(
                        &DeployKeyError::Io {
                            reason: "host key is not yet trusted; connect once to verify its fingerprint"
                                .to_owned(),
                        },
                        locale,
                    ));
                }
                ChainEvent::ProxyConfirmation { .. } => {
                    session.close();
                    return DeployHostState::Cancelled;
                }
                ChainEvent::HopStarted(_)
                | ChainEvent::HopReady(_)
                | ChainEvent::Data(_)
                | ChainEvent::Exited { .. }
                | ChainEvent::X11 { .. }
                | ChainEvent::AgentForward { .. }
                | ChainEvent::Platform(_) => {}
            }
        }
        if connected {
            if let Some(transport) = session.shared_transport() {
                break transport;
            }
            session.close();
            return DeployHostState::Failed(localized_deploy_error(
                &DeployKeyError::SftpUnavailable {
                    reason: "shared SSH transport was not established".to_owned(),
                },
                locale,
            ));
        }
        tokio::time::sleep(DEPLOY_POLL_INTERVAL).await;
    };

    let outcome = deploy_public_key(&transport, &authorized_key, &cancel).await;
    session.close();
    drop(transport);

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(DeployKeyError::Cancelled) => return DeployHostState::Cancelled,
        Err(error) => return DeployHostState::Failed(localized_deploy_error(&error, locale)),
    };

    // Post-deploy non-destructive verification using the deployed Vault private key.
    let (verified, detail) = match plan.verify {
        Some(verify_req) if !cancel.load(Ordering::SeqCst) => {
            match verify_deployed_key_chain(verify_req, &cancel).await {
                Ok(()) => (true, None),
                Err(DeployKeyError::Cancelled) => (false, None),
                Err(err) => (false, Some(localized_deploy_error(&err, locale))),
            }
        }
        _ => (false, None),
    };

    match outcome {
        DeployKeyOutcome::Deployed { .. } => DeployHostState::Deployed { verified, detail },
        DeployKeyOutcome::AlreadyPresent { .. } => {
            DeployHostState::AlreadyPresent { verified, detail }
        }
    }
}

impl ShelluneView {
    /// Opens the one-click SSH public key deployment modal, optionally pre-selecting a
    /// Vault key and/or one or more saved SSH hosts (R6).
    pub(crate) fn open_deploy_key_modal(
        &mut self,
        key_id: Option<KeyId>,
        preselected_hosts: Vec<HostId>,
        cx: &mut Context<Self>,
    ) {
        self.home_menu = None;
        self.host_menu = None;
        self.open_picker = None;
        if self.vault_locked() {
            self.security_begin(Vec::new(), cx);
            return;
        }
        let chosen_key = key_id
            .filter(|id| {
                self.security
                    .content()
                    .and_then(|v| v.key(*id))
                    .is_some_and(|k| k.meta().is_live())
            })
            .or_else(|| {
                self.security.content().and_then(|vault| {
                    vault
                        .keys()
                        .find(|k| k.meta().is_live())
                        .map(|k| k.meta().id())
                })
            });
        let selected_hosts: BTreeSet<HostId> = preselected_hosts
            .into_iter()
            .filter(|id| self.book.host(*id).is_some())
            .collect();
        self.deploy_key_modal = Some(DeployKeyModal {
            focus: cx.focus_handle(),
            key_id: chosen_key,
            selected_hosts,
            running: false,
            cancel: None,
            task: None,
            results: BTreeMap::new(),
            switched_count: None,
            scroll: ScrollHandle::new(),
            error: None,
        });
        cx.notify();
    }

    /// Cancels any active deployment and closes the modal.
    pub(crate) fn close_deploy_key_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(mut modal) = self.deploy_key_modal.take() {
            if let Some(cancel) = modal.cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            modal.task = None;
            self.restore_focus_pending = true;
            cx.notify();
        }
    }

    /// Cancels an in-flight deployment while keeping the modal open to inspect results.
    pub(crate) fn cancel_deploy_public_key(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = self.deploy_key_modal.as_mut()
            && let Some(cancel) = &modal.cancel
        {
            cancel.store(true, Ordering::SeqCst);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn deploy_key_selected_hosts_for_test(&self) -> Vec<HostId> {
        self.deploy_key_modal
            .as_ref()
            .map(|m| m.selected_hosts.iter().copied().collect())
            .unwrap_or_default()
    }

    fn build_deploy_plan(
        &mut self,
        target: &HostConfig,
        verify_key: Option<&SecretString>,
        cx: &mut Context<Self>,
    ) -> DeployHostPlan {
        let mut connect_draft =
            ChainDraft::prepare_with_groups(self.book.hosts(), target, &self.groups)
                .with_connection_defaults(self.connection_defaults())
                .with_security_profile(self.ssh_security_profile());
        if let Some(fault) = connect_draft.fault() {
            return DeployHostPlan {
                host_id: target.id(),
                connect: Err(fault.to_owned()),
                verify: None,
            };
        }
        let mut verify_draft = verify_key.map(|_| {
            ChainDraft::prepare_with_groups(self.book.hosts(), target, &self.groups)
                .with_connection_defaults(self.connection_defaults())
                .with_security_profile(self.ssh_security_profile())
        });

        let trust = self.effective_trust();
        for hop_id in connect_draft.order().to_vec() {
            let Some(hop_host) = connect_draft.host(hop_id).cloned() else {
                return DeployHostPlan {
                    host_id: target.id(),
                    connect: Err("jump host is missing from saved hosts".to_owned()),
                    verify: None,
                };
            };
            let secret = self.saved_secret(&hop_host, cx).ok().flatten();
            let resolve_hop_auth = || -> Result<AuthMethod, String> {
                match remote::stored_auth_with_groups(
                    &hop_host,
                    &self.groups,
                    secret.as_ref(),
                    self.security.content(),
                ) {
                    Some(auth) => Ok(auth),
                    None => match hop_host.auth() {
                        None => {
                            let preferred = hop_host
                                .identity_file()
                                .map(str::trim)
                                .filter(|p| !p.is_empty())
                                .map(|p| vec![p.to_owned()])
                                .unwrap_or_default();
                            Ok(remote::automatic_auth_with(preferred, Vec::new(), None))
                        }
                        Some(_) => Err(copy::fill(
                            copy::ux().batch_reason_no_credential,
                            &[("host", hop_host.name())],
                        )),
                    },
                }
            };
            let auth = match resolve_hop_auth() {
                Ok(auth) => auth,
                Err(reason) => {
                    return DeployHostPlan {
                        host_id: target.id(),
                        connect: Err(reason),
                        verify: None,
                    };
                }
            };
            let known = remote::known_host_key(&trust, &hop_host);
            let known_keys = remote::known_host_keys(&trust, &hop_host);
            let profile = hop_host.effective_security_profile(self.ssh_security_profile());
            connect_draft.push_auth(
                shellune_ssh::HopAuth::new(hop_id, auth, known.clone())
                    .with_known_keys(known_keys.clone())
                    .with_security_profile(profile),
            );
            if let Some(v_draft) = verify_draft.as_mut() {
                let v_auth = if hop_id == target.id()
                    && let Some(key_pem) = verify_key
                {
                    AuthMethod::ManagedKey {
                        private_key: key_pem.clone(),
                    }
                } else {
                    match resolve_hop_auth() {
                        Ok(auth) => auth,
                        Err(_) => {
                            verify_draft = None;
                            continue;
                        }
                    }
                };
                v_draft.push_auth(
                    shellune_ssh::HopAuth::new(hop_id, v_auth, known)
                        .with_known_keys(known_keys)
                        .with_security_profile(profile),
                );
            }
        }

        if let Some(cred_id) = connect_draft.proxy_credential() {
            match self
                .security
                .content()
                .and_then(|v| v.credential(cred_id))
                .and_then(|r| r.secret())
                .cloned()
            {
                Some(secret) => {
                    connect_draft.set_proxy_secret(secret.clone());
                    if let Some(v_draft) = verify_draft.as_mut() {
                        v_draft.set_proxy_secret(secret);
                    }
                }
                None => {
                    return DeployHostPlan {
                        host_id: target.id(),
                        connect: Err(copy::proxy().credential_unavailable.to_owned()),
                        verify: None,
                    };
                }
            }
        }

        let connect = connect_draft
            .into_request(shellune_ssh::PtySize::new(80, 24))
            .ok_or_else(|| "could not assemble SSH connection request".to_owned());
        let verify =
            verify_draft.and_then(|draft| draft.into_request(shellune_ssh::PtySize::new(80, 24)));
        DeployHostPlan {
            host_id: target.id(),
            connect,
            verify,
        }
    }

    /// Starts deploying the chosen Vault public key to every selected SSH host (R6).
    pub(crate) fn start_deploy_public_key(&mut self, cx: &mut Context<Self>) {
        let locale = self.workspace.locale();
        let minimal = copy::minimal_ux::minimal_ux_for(locale);
        let Some((key_id, host_ids)) = self.deploy_key_modal.as_ref().and_then(|modal| {
            if modal.running {
                return None;
            }
            Some((
                modal.key_id?,
                modal.selected_hosts.iter().copied().collect::<Vec<_>>(),
            ))
        }) else {
            return;
        };
        if host_ids.is_empty() {
            return;
        }
        let Some((authorized_key, private_key)) = self
            .security
            .content()
            .and_then(|vault| vault.key(key_id))
            .filter(|record| record.meta().is_live())
            .map(|record| {
                (
                    record.meta().public_key().to_owned(),
                    record.private_key().cloned(),
                )
            })
        else {
            if let Some(modal) = self.deploy_key_modal.as_mut() {
                modal.error = Some(minimal.deploy_key_err_invalid.to_owned());
            }
            cx.notify();
            return;
        };

        let mut plans = Vec::with_capacity(host_ids.len());
        let mut initial_results = BTreeMap::new();
        for host_id in &host_ids {
            initial_results.insert(*host_id, DeployHostState::Waiting);
            if let Some(host) = self.book.host(*host_id).cloned() {
                plans.push(self.build_deploy_plan(&host, private_key.as_ref(), cx));
            } else {
                plans.push(DeployHostPlan {
                    host_id: *host_id,
                    connect: Err(copy::ux().batch_reason_missing_host.to_owned()),
                    verify: None,
                });
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_task = Arc::clone(&cancel);
        #[cfg(test)]
        let test_runner = self.deploy_key_test_runner.clone();

        let task = cx.spawn(async move |this, cx| {
            for plan in plans {
                let host_id = plan.host_id;
                if cancel_task.load(Ordering::SeqCst) {
                    let _ = this.update(cx, |view, cx| {
                        if let Some(modal) = view.deploy_key_modal.as_mut() {
                            modal.results.insert(host_id, DeployHostState::Cancelled);
                            cx.notify();
                        }
                    });
                    continue;
                }
                let _ = this.update(cx, |view, cx| {
                    if let Some(modal) = view.deploy_key_modal.as_mut() {
                        modal.results.insert(host_id, DeployHostState::Running);
                        cx.notify();
                    }
                });

                let key_line = authorized_key.clone();
                let cancel_one = Arc::clone(&cancel_task);
                #[cfg(test)]
                let runner = test_runner.clone();
                let state = cx
                    .background_executor()
                    .spawn(async move {
                        #[cfg(test)]
                        if let Some(runner) = runner {
                            return match runner(host_id, &key_line, &cancel_one) {
                                Ok((DeployKeyOutcome::Deployed { .. }, verified, detail)) => {
                                    DeployHostState::Deployed { verified, detail }
                                }
                                Ok((DeployKeyOutcome::AlreadyPresent { .. }, verified, detail)) => {
                                    DeployHostState::AlreadyPresent { verified, detail }
                                }
                                Err(DeployKeyError::Cancelled) => DeployHostState::Cancelled,
                                Err(err) => {
                                    DeployHostState::Failed(localized_deploy_error(&err, locale))
                                }
                            };
                        }
                        match deploy_runtime() {
                            Ok(rt) => {
                                rt.block_on(run_deploy_on_host(plan, key_line, cancel_one, locale))
                            }
                            Err(reason) => DeployHostState::Failed(reason),
                        }
                    })
                    .await;

                let _ = this.update(cx, |view, cx| {
                    if let Some(modal) = view.deploy_key_modal.as_mut() {
                        modal.results.insert(host_id, state);
                        cx.notify();
                    }
                });
            }

            let _ = this.update(cx, |view, cx| {
                if let Some(modal) = view.deploy_key_modal.as_mut() {
                    modal.running = false;
                    modal.task = None;
                    cx.notify();
                }
            });
        });

        if let Some(modal) = self.deploy_key_modal.as_mut() {
            modal.running = true;
            modal.cancel = Some(cancel);
            modal.results = initial_results;
            modal.switched_count = None;
            modal.error = None;
            modal.task = Some(task);
        }
        cx.notify();
    }

    /// Switches authentication of all verified deployed/present hosts to the deployed
    /// Vault key in one click (R6). Hosts whose post-deploy verification did not pass
    /// are intentionally skipped to avoid locking the user out.
    pub(crate) fn switch_deployed_hosts_to_key(&mut self, cx: &mut Context<Self>) {
        if self.refuse_save_while_unreadable(cx) {
            return;
        }
        let Some((key_id, targets)) = self.deploy_key_modal.as_ref().and_then(|modal| {
            let key_id = modal.key_id?;
            let ids: Vec<HostId> = modal
                .results
                .iter()
                .filter(|(_, state)| state.is_verified_success())
                .map(|(id, _)| *id)
                .collect();
            Some((key_id, ids))
        }) else {
            return;
        };
        if targets.is_empty() {
            return;
        }
        let mut next = self.book.clone();
        let mut changed = 0usize;
        for id in targets {
            let Some(mut host) = next.host(id).cloned() else {
                continue;
            };
            host.set_auth(Some(AuthMethodKind::ManagedKey));
            host.set_managed_key_id(Some(key_id));
            host.set_credential_id(None);
            host.set_identity_file(None::<String>);
            if next.update(host, id).is_ok() {
                changed += 1;
            }
        }
        if changed == 0 {
            return;
        }
        match self.write_hosts_file(&next) {
            Ok(()) => {
                self.book = next;
                self.key_presence.forget();
                self.note_data_changed(cx);
                let items = self.book.hosts().to_vec();
                self.workspace.replace_hosts(SectionStatus::Ready, items);
                let minimal = copy::minimal_ux::minimal_ux_for(self.workspace.locale());
                let notice = copy::fill(
                    minimal.deploy_key_switched_notice,
                    &[("count", &changed.to_string())],
                );
                if let Some(modal) = self.deploy_key_modal.as_mut() {
                    modal.switched_count = Some(changed);
                    modal.error = None;
                }
                self.security_set_notice(Tone::Positive, notice, cx);
                self.security_reconcile(cx);
                cx.notify();
            }
            Err(error) => {
                if let Some(modal) = self.deploy_key_modal.as_mut() {
                    modal.error = Some(error.to_string());
                }
                cx.notify();
            }
        }
    }

    /// Renders the one-click SSH public key deployment modal overlay when open (R6).
    pub(in crate::app::view) fn deploy_key_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let modal = self.deploy_key_modal.as_ref()?;
        let metrics = self.metrics();
        let strings = self.strings();
        let locale = self.workspace.locale();
        let minimal = copy::minimal_ux::minimal_ux_for(locale);
        let sec_strings = self.security_strings();

        let live_keys: Vec<(KeyId, String, String)> = self
            .security
            .content()
            .map(|vault| {
                vault
                    .keys()
                    .filter(|k| k.meta().is_live())
                    .map(|k| {
                        (
                            k.meta().id(),
                            k.meta().name().to_owned(),
                            k.meta().fingerprint().to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let (header, subtitle) = self.modal_header(
            minimal.deploy_key_title.to_owned(),
            Some(minimal.deploy_key_subtitle.to_owned()),
            "security.deploy.close",
            cx,
            |this, cx| this.close_deploy_key_modal(cx),
        );

        let mut body = div()
            .flex()
            .flex_col()
            .gap(metrics.space(spacing::BASE))
            .px(metrics.space(spacing::LOOSE))
            .pt(metrics.space(spacing::HAIRLINE))
            .pb(metrics.space(spacing::BASE))
            .debug_selector(|| "security.deploy.body".to_owned());

        if let Some(reason) = &modal.error {
            body = body.child(
                components::banner(Tone::Danger, metrics)
                    .debug_selector(|| "security.deploy.error".to_owned())
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(SharedString::from(reason.clone())),
            );
        }

        // Key selector
        if live_keys.is_empty() {
            body = body.child(
                components::banner(Tone::Warning, metrics)
                    .debug_selector(|| "security.deploy.no-keys".to_owned())
                    .whitespace_normal()
                    .text_color(theme::swatch(palette::TEXT_PRIMARY))
                    .child(sec_strings.empty_keys),
            );
        } else {
            let mut keys_row = components::segmented_lines(metrics)
                .debug_selector(|| "security.deploy.keys".to_owned());
            for (idx, (id, name, _fp)) in live_keys.iter().enumerate() {
                let chosen = modal.key_id == Some(*id);
                let id = *id;
                let selector = format!("security.deploy.key.{idx}");
                keys_row = keys_row.child(
                    components::segment(name.clone(), chosen, metrics)
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .when(!modal.running, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(m) = this.deploy_key_modal.as_mut() {
                                    m.key_id = Some(id);
                                    m.results.clear();
                                    m.switched_count = None;
                                    m.error = None;
                                    cx.notify();
                                }
                            }))
                        }),
                );
            }
            let chosen_fp = modal
                .key_id
                .and_then(|id| live_keys.iter().find(|(k, _, _)| *k == id))
                .map(|(_, _, fp)| fp.clone());
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(metrics.space(spacing::HAIRLINE))
                    .child(components::form_label(sec_strings.host_key_pick, metrics))
                    .child(keys_row)
                    .when_some(chosen_fp, |col, fp| {
                        col.child(
                            div()
                                .font_family(crate::app::terminal::monospace_family())
                                .text_size(metrics.caption_size())
                                .text_color(theme::swatch(palette::TEXT_MUTED))
                                .child(SharedString::from(fp)),
                        )
                    }),
            );
        }

        // Host multi-select & live per-host status list
        let ssh_hosts = self.book.hosts();
        if ssh_hosts.is_empty() {
            body = body.child(
                div()
                    .text_size(metrics.caption_size())
                    .text_color(theme::swatch(palette::TEXT_SECONDARY))
                    .debug_selector(|| "security.deploy.no-hosts".to_owned())
                    .child(minimal.deploy_key_no_ssh_hosts),
            );
        } else {
            let all_selected = modal.selected_hosts.len() == ssh_hosts.len();
            let all_ids: Vec<HostId> = ssh_hosts.iter().map(HostConfig::id).collect();
            let mut host_list = div()
                .flex()
                .flex_col()
                .gap(metrics.space(spacing::HAIRLINE))
                .debug_selector(|| "security.deploy.hosts".to_owned())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(components::form_label(
                            format!(
                                "{}  {} / {}",
                                minimal.deploy_key_select_hosts,
                                modal.selected_hosts.len(),
                                ssh_hosts.len()
                            ),
                            metrics,
                        ))
                        .when(!modal.running, |header_row| {
                            header_row.child(
                                components::compact_button(
                                    if all_selected {
                                        sec_strings.clear_choice
                                    } else {
                                        sec_strings.choose_all
                                    },
                                    Variant::Ghost,
                                    metrics,
                                )
                                .id("security.deploy.toggle-all")
                                .debug_selector(|| "security.deploy.toggle-all".to_owned())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(m) = this.deploy_key_modal.as_mut() {
                                            if all_selected {
                                                m.selected_hosts.clear();
                                            } else {
                                                m.selected_hosts =
                                                    all_ids.iter().copied().collect();
                                            }
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        }),
                );

            for (idx, host) in ssh_hosts.iter().enumerate() {
                let id = host.id();
                let checked = modal.selected_hosts.contains(&id);
                let result = modal.results.get(&id);
                let (status_label, status_tone, verify_detail) = match result {
                    None => (None, Tone::Neutral, None),
                    Some(DeployHostState::Waiting) => (
                        Some(minimal.deploy_key_status_pending.to_owned()),
                        Tone::Neutral,
                        None,
                    ),
                    Some(DeployHostState::Running) => (
                        Some(minimal.deploy_key_running.to_owned()),
                        Tone::Info,
                        None,
                    ),
                    Some(DeployHostState::Deployed { verified: true, .. }) => (
                        Some(format!(
                            "{} · {}",
                            minimal.deploy_key_status_deployed, minimal.deploy_key_status_verified
                        )),
                        Tone::Positive,
                        None,
                    ),
                    Some(DeployHostState::Deployed {
                        verified: false,
                        detail,
                    }) => {
                        let suffix = if detail.is_some() {
                            minimal.deploy_key_status_verify_failed
                        } else {
                            minimal.deploy_key_status_unverified
                        };
                        (
                            Some(format!("{} · {suffix}", minimal.deploy_key_status_deployed)),
                            Tone::Warning,
                            detail.clone(),
                        )
                    }
                    Some(DeployHostState::AlreadyPresent { verified: true, .. }) => (
                        Some(format!(
                            "{} · {}",
                            minimal.deploy_key_status_present, minimal.deploy_key_status_verified
                        )),
                        Tone::Positive,
                        None,
                    ),
                    Some(DeployHostState::AlreadyPresent {
                        verified: false,
                        detail,
                    }) => {
                        let suffix = if detail.is_some() {
                            minimal.deploy_key_status_verify_failed
                        } else {
                            minimal.deploy_key_status_unverified
                        };
                        (
                            Some(format!("{} · {suffix}", minimal.deploy_key_status_present)),
                            Tone::Warning,
                            detail.clone(),
                        )
                    }
                    Some(DeployHostState::Failed(reason)) => {
                        (Some(reason.clone()), Tone::Danger, None)
                    }
                    Some(DeployHostState::Cancelled) => (
                        Some(minimal.deploy_key_status_cancelled.to_owned()),
                        Tone::Warning,
                        None,
                    ),
                };
                let selector = format!("security.deploy.host.{idx}");
                let target_text = self.saved_ssh_target(host);
                let tooltip_detail = verify_detail.clone();
                host_list = host_list.child(
                    div()
                        .id(SharedString::from(format!("deploy-host-{id}")))
                        .debug_selector(move || selector.clone())
                        .flex()
                        .items_center()
                        .gap(metrics.space(spacing::TIGHT))
                        .px(metrics.space(spacing::TIGHT))
                        .py(metrics.space(spacing::HAIRLINE))
                        .rounded(metrics.radius_small())
                        .when(!modal.running, |row| {
                            row.cursor_pointer()
                                .hover(|style| style.bg(theme::swatch(palette::SURFACE_HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(m) = this.deploy_key_modal.as_mut() {
                                        if !m.selected_hosts.remove(&id) {
                                            m.selected_hosts.insert(id);
                                        }
                                        cx.notify();
                                    }
                                }))
                        })
                        .child(components::checkbox_box(checked, metrics))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(metrics.label_size())
                                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                                        .child(SharedString::from(host.name().to_owned())),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(crate::app::terminal::monospace_family())
                                        .text_size(metrics.caption_size())
                                        .text_color(theme::swatch(palette::TEXT_SECONDARY))
                                        .child(SharedString::from(target_text)),
                                )
                                .when_some(verify_detail, |col, reason| {
                                    col.child(
                                        div()
                                            .whitespace_normal()
                                            .text_size(metrics.caption_size())
                                            .text_color(Tone::Warning.text())
                                            .debug_selector(move || {
                                                format!("security.deploy.host.detail.{idx}")
                                            })
                                            .child(SharedString::from(reason)),
                                    )
                                }),
                        )
                        .when_some(status_label, |row, text| {
                            let status_el = div()
                                .id(SharedString::from(format!("deploy-host-status-{id}")))
                                .flex_none()
                                .max_w(metrics.scale(240.0))
                                .truncate()
                                .text_size(metrics.caption_size())
                                .font_weight(metrics.medium_weight())
                                .text_color(status_tone.text())
                                .debug_selector(move || {
                                    format!("security.deploy.host.status.{idx}")
                                })
                                .when_some(tooltip_detail, |el, tip| {
                                    el.tooltip(components::tooltip(tip))
                                })
                                .child(SharedString::from(text));
                            row.child(status_el)
                        }),
                );
            }
            body = body.child(host_list);
        }

        // Summary + one-click switch auth when deployment finishes
        let deployed_count = modal
            .results
            .values()
            .filter(|s| matches!(s, DeployHostState::Deployed { .. }))
            .count();
        let present_count = modal
            .results
            .values()
            .filter(|s| matches!(s, DeployHostState::AlreadyPresent { .. }))
            .count();
        let failed_count = modal
            .results
            .values()
            .filter(|s| matches!(s, DeployHostState::Failed(_)))
            .count();
        let verified_count = modal
            .results
            .values()
            .filter(|s| s.is_verified_success())
            .count();
        let unverified_count = modal
            .results
            .values()
            .filter(|s| s.is_unverified_write())
            .count();
        if !modal.running && !modal.results.is_empty() {
            if unverified_count > 0 {
                body = body.child(
                    components::banner(Tone::Warning, metrics)
                        .debug_selector(|| "security.deploy.verify-warning".to_owned())
                        .whitespace_normal()
                        .text_color(theme::swatch(palette::TEXT_PRIMARY))
                        .child(SharedString::from(copy::fill(
                            minimal.deploy_key_unverified_warning,
                            &[("count", &unverified_count.to_string())],
                        ))),
                );
            }
            let summary = copy::fill(
                minimal.deploy_key_summary,
                &[
                    ("deployed", &deployed_count.to_string()),
                    ("present", &present_count.to_string()),
                    ("failed", &failed_count.to_string()),
                ],
            );
            let switch_label = if unverified_count > 0 {
                copy::fill(
                    minimal.deploy_key_switch_auth_verified,
                    &[("count", &verified_count.to_string())],
                )
            } else {
                minimal.deploy_key_switch_auth.to_owned()
            };
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(metrics.space(spacing::TIGHT))
                    .debug_selector(|| "security.deploy.summary".to_owned())
                    .child(
                        div()
                            .text_size(metrics.caption_size())
                            .text_color(theme::swatch(palette::TEXT_SECONDARY))
                            .child(SharedString::from(summary)),
                    )
                    .when(
                        verified_count > 0 && modal.switched_count.is_none(),
                        |row| {
                            row.child(
                                components::compact_button(switch_label, Variant::Primary, metrics)
                                    .id("security.deploy.switch-auth")
                                    .debug_selector(|| "security.deploy.switch-auth".to_owned())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.switch_deployed_hosts_to_key(cx);
                                    })),
                            )
                        },
                    )
                    .when_some(modal.switched_count, |row, count| {
                        row.child(
                            div()
                                .text_size(metrics.caption_size())
                                .font_weight(metrics.medium_weight())
                                .text_color(Tone::Positive.text())
                                .debug_selector(|| "security.deploy.switched".to_owned())
                                .child(SharedString::from(copy::fill(
                                    minimal.deploy_key_switched_notice,
                                    &[("count", &count.to_string())],
                                ))),
                        )
                    }),
            );
        }

        let can_start =
            !modal.running && modal.key_id.is_some() && !modal.selected_hosts.is_empty();
        let start_label = copy::fill(
            minimal.deploy_key_start,
            &[("count", &modal.selected_hosts.len().to_string())],
        );
        let footer = components::modal_footer(metrics)
            .child(div().flex_1())
            .when(modal.running, |footer| {
                footer.child(self.dialog_button(
                    "security.deploy.cancel".into(),
                    minimal.deploy_key_cancel,
                    Variant::Danger,
                    cx,
                    |this, cx| this.cancel_deploy_public_key(cx),
                ))
            })
            .when(!modal.running, |footer| {
                footer
                    .child(self.dialog_button(
                        "security.deploy.close.btn".into(),
                        strings.host_cancel,
                        Variant::Soft,
                        cx,
                        |this, cx| this.close_deploy_key_modal(cx),
                    ))
                    .child(
                        components::button_with_state(
                            start_label,
                            Variant::Primary,
                            if can_start {
                                ControlState::Resting
                            } else {
                                ControlState::Disabled
                            },
                            metrics,
                        )
                        .id("security.deploy.start")
                        .debug_selector(|| "security.deploy.start".to_owned())
                        .when(can_start, |btn| {
                            btn.on_click(cx.listener(|this, _, _, cx| {
                                this.start_deploy_public_key(cx);
                            }))
                        }),
                    )
            });

        Some(
            self.modal_with(
                window,
                DEPLOY_MODAL_ID,
                DEPLOY_MODAL_WIDTH,
                ModalContent {
                    header,
                    subtitle,
                    body: body.into_any_element(),
                    footer: Some(footer),
                },
                ModalBehaviour {
                    scroll: Some(modal.scroll.clone()),
                    dismiss: Some(Box::new(cx.listener(|this, _, _, cx| {
                        this.close_deploy_key_modal(cx);
                    }))),
                    ..Default::default()
                },
            )
            .track_focus(&modal.focus)
            .on_key_down(cx.listener(
                |this, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "escape"
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                    {
                        this.close_deploy_key_modal(cx);
                        cx.stop_propagation();
                    }
                },
            )),
        )
    }
}
