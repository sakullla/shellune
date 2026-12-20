//! An ordered SSH jump chain with one trust decision and one ProxyCommand per hop.
//!
//! The chain is built from the saved host graph before anything is dialled. A
//! cycle, a missing hop, a missing credential or a host that asks for both a
//! jump list and a ProxyCommand stops the attempt with a message and leaves no
//! socket and no process behind. Every other hop is opened in order. Its stream
//! is a direct TCP connection, a direct-tcpip channel through the previous hop,
//! or a ProxyCommand the user has just confirmed. When the target, or else the first
//! hop itself, names a SOCKS5 or HTTP CONNECT proxy, the first hop is dialled
//! through that proxy, so a chain runs "proxy, then each jump, then
//! the target" (R5, see [`ConnectionProxy`]). Trust and authentication
//! belong to that hop's host id, address and port, not to the final target.
//!
//! Cancelling or failing tears the chain down from the far end: the hop that
//! was still opening, then each earlier hop, including its child process. A hop
//! that is no longer asking refuses a late trust answer, so a closed node cannot
//! be accepted after the attempt has moved on or stopped.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

use russh::client::{self, Handler};
use russh::{Channel, ChannelMsg, Disconnect};
use shellune_core::{
    AuthMethod, ConnectionPolicy, HostConfig, HostId, ProxyConfig, SecretString,
    SshSecurityProfile, X11Forwarding, connection_jump_fault,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

use crate::agent::{self, AgentForwardGate, AgentForwardStatus};
use crate::error::{ChainFailure, ConnectError, HopLocation};
use crate::forwarding::{self, ForwardLink};
use crate::hostkey::{HostKeyPrompt, HostKeyVerdict, KnownHostKey, KnownHostKeys, PresentedKey};
use crate::proxy;
use crate::security::{self, NegotiatedSecurity};
use crate::session::{
    AUTH_CHALLENGE_TIMEOUT, AuthChallenge, ChallengeContext, ChallengeSlot, Command, DialFailure,
    HandshakeProgress, HandshakeStage, Material, PtySize, SharedSshTransport, SharedTransportInner,
    ShellRequest, ShellRequestQueue, ShellSession, TERM_VALUE, authenticate, disconnect_detail,
    finish_dial, has_remaining_transport_holders, open_exec_channel, open_sftp_channel,
    spawn_additional_shell,
};
use crate::sftp::{self, ChannelFailure, FileLink};
use crate::transfer::{self, TransferLink};
use crate::transport::{self, Cancel, IoStream, ProxyProcess};
use crate::x11::{self, X11Gate, X11Notice, X11Status};

/// The longest a close waits for the chain worker to confirm its end (R7).
///
/// The worker gives an orderly disconnect one second of grace after the close is
/// signalled, so a healthy answer arrives inside a second and a half. A worker
/// that outlives the bound is stuck underneath the system, not busy: the chain is
/// disconnected locally either way, and the close says what it could not confirm
/// instead of vanishing silently.
const CHAIN_CLOSE_ACK_TIMEOUT: Duration = Duration::from_millis(1500);

/// Credentials and the stored trust decision for one hop.
///
/// The password or passphrase stays inside [`AuthMethod`] and is moved into the
/// attempt. It is not cloned into a second chain and it is not written into an
/// event.
pub struct HopAuth {
    /// The saved host these credentials belong to.
    pub host_id: HostId,
    /// The one authentication method this hop will try.
    pub auth: AuthMethod,
    /// What the trust records say about this hop before the attempt.
    pub known: KnownHostKey,
    /// Optional multi-algorithm trust set overriding legacy `known` (R3).
    known_keys: Option<KnownHostKeys>,
    /// Optional per-hop SSH transport security profile override (R2).
    security_profile: Option<SshSecurityProfile>,
    /// The password of this host's proxy user, read from the vault by the caller (R5).
    proxy_secret: Option<SecretString>,
}

impl HopAuth {
    /// One hop's credentials and trust decision.
    #[must_use]
    pub fn new(host_id: HostId, auth: AuthMethod, known: KnownHostKey) -> Self {
        Self {
            host_id,
            auth,
            known,
            known_keys: None,
            security_profile: None,
            proxy_secret: None,
        }
    }

    /// The password that signs in to this host's proxy (R5).
    ///
    /// It is used only when this host's proxy is the one the connection leaves
    /// through (see [`ConnectionProxy`]), which signs in for the first hop even
    /// when that hop is a jump host. It is offered only together with the proxy's
    /// user, and never appears in an event or an error.
    #[must_use]
    pub fn with_proxy_secret(mut self, secret: SecretString) -> Self {
        self.proxy_secret = Some(secret);
        self
    }

    /// Attaches a multi-algorithm [`KnownHostKeys`] trust set for this hop (R3).
    #[must_use]
    pub fn with_known_keys(mut self, known_keys: KnownHostKeys) -> Self {
        self.known_keys = Some(known_keys);
        self
    }

    /// Overrides the SSH transport security profile for this hop (R2).
    #[must_use]
    pub fn with_security_profile(mut self, profile: SshSecurityProfile) -> Self {
        self.security_profile = Some(profile);
        self
    }

    /// Effective multi-algorithm trust set for this hop.
    #[must_use]
    pub fn effective_known_keys(&self) -> KnownHostKeys {
        self.known_keys
            .clone()
            .unwrap_or_else(|| KnownHostKeys::from(self.known.clone()))
    }
}

/// What the chain reports, each of them tied to the hop that caused it.
#[derive(Debug)]
pub enum ChainEvent {
    /// This hop is about to be dialled.
    HopStarted(HopLocation),
    /// This hop's server identity is unknown and has to be decided.
    HostKeyPrompt {
        /// The hop that presented the key.
        hop: HopLocation,
        /// The question, addressed to that hop's host and port.
        prompt: HostKeyPrompt,
    },
    /// A ProxyCommand will not run until it is confirmed.
    ProxyConfirmation {
        /// The hop the command would reach.
        hop: HopLocation,
        /// The command with tokens expanded. This is what would be executed.
        command: String,
    },
    /// This hop asked for interactive authentication responses (`keyboard-interactive`).
    AuthChallenge {
        /// The hop that issued the challenge.
        hop: HopLocation,
        /// The prompts to present to the user.
        challenge: AuthChallenge,
    },
    /// This hop accepted the credentials. It is not the target shell yet.
    HopReady(HopLocation),
    /// The target shell is running on this hop.
    Connected {
        /// The target hop.
        hop: HopLocation,
    },
    /// Bytes the target shell produced.
    Data(Vec<u8>),
    /// The target shell ended.
    Exited {
        /// Exit status, when the server reported one.
        code: Option<u32>,
    },
    /// What the target's X11 forwarding is doing (R11).
    ///
    /// A failure here is not a session failure: the terminal keeps working, and the
    /// status says why no remote program can reach the local display.
    X11 {
        /// The target hop whose session it belongs to.
        hop: HopLocation,
        /// Off, enabling, ready or failed.
        status: X11Status,
    },
    /// What the target's SSH agent forwarding is doing (R1).
    ///
    /// A failure here is not a session failure: the terminal keeps working without
    /// agent forwarding.
    AgentForward {
        /// The target hop whose session it belongs to.
        hop: HopLocation,
        /// Off, enabling, ready or failed.
        status: AgentForwardStatus,
    },
    /// The operating system the target said it runs, when the request asked (see
    /// [`ChainRequest::with_platform_probe`]).
    Platform(String),
    /// The attempt failed, or a live chain stopped.
    Failed(ChainFailure),
}

/// Everything one jump attempt needs.
///
/// Building the request does not open a socket and does not start a process.
/// Those happen, if at all, after [`ChainSession::connect`] and only once a
/// hop's own checks have passed.
pub struct ChainRequest {
    hosts: Vec<HostConfig>,
    target: HostId,
    auth: Vec<HopAuth>,
    size: PtySize,
    /// Keepalive and the per-hop deadline, resolved once for the whole chain (R20).
    ///
    /// One policy covers every hop: a chain to a host is one connection attempt, and a
    /// hop that probed differently from the target would make the reported behaviour
    /// impossible to explain. The target host's choice is what the caller resolves
    /// against the global defaults.
    policy: ConnectionPolicy,
    open_shell: bool,
    /// How this attempt forwards X11, chosen for this connection (R11).
    x11: X11Forwarding,
    /// Whether the target hop explicitly requests SSH agent forwarding (R1).
    ///
    /// Intermediate jump hops never forward the local SSH agent.
    forward_agent: bool,
    /// Timeout for answering one `keyboard-interactive` prompt on any hop.
    auth_challenge_timeout: Duration,
    /// Whether the target is asked which system it runs once its shell is up.
    probe_platform: bool,
    /// Default SSH transport security profile for hops that do not override it (R2).
    security_profile: SshSecurityProfile,
}

impl ChainRequest {
    /// A chain aimed at `target` through the saved host graph.
    #[must_use]
    pub fn new(hosts: Vec<HostConfig>, target: HostId, auth: Vec<HopAuth>, size: PtySize) -> Self {
        Self {
            hosts,
            target,
            auth,
            size,
            policy: ConnectionPolicy::default(),
            open_shell: true,
            x11: X11Forwarding::Off,
            forward_agent: false,
            auth_challenge_timeout: AUTH_CHALLENGE_TIMEOUT,
            probe_platform: false,
            security_profile: SshSecurityProfile::Modern,
        }
    }

    /// Sets the default SSH transport security profile for hops without a per-host override (R2).
    #[must_use]
    pub fn with_security_profile(mut self, profile: SshSecurityProfile) -> Self {
        self.security_profile = profile;
        self
    }

    /// The same chain, asking the target which operating system it runs once its
    /// shell is up; the answer arrives as [`ChainEvent::Platform`].
    #[must_use]
    pub fn with_platform_probe(mut self, on: bool) -> Self {
        self.probe_platform = on;
        self
    }

    /// The same chain, asking the target for X11 forwarding.
    ///
    /// The mode belongs to this attempt alone: the host's saved default only decided
    /// what the connection form started with. Everything else - trust, authentication,
    /// jumps - stays as it was, because forwarding runs on the connection the shell
    /// already authenticated.
    #[must_use]
    pub fn with_x11(mut self, mode: X11Forwarding) -> Self {
        self.x11 = mode;
        self
    }

    /// The same chain, opting into SSH agent forwarding on the target hop only (R1).
    #[must_use]
    pub fn with_forward_agent(mut self, enabled: bool) -> Self {
        self.forward_agent = enabled;
        self
    }

    /// The same chain with a custom timeout for `keyboard-interactive` prompts.
    #[must_use]
    pub fn with_auth_challenge_timeout(mut self, timeout: Duration) -> Self {
        self.auth_challenge_timeout = timeout;
        self
    }

    /// The same chain without a shell on the target.
    ///
    /// Trust and authentication are unchanged. The target reports connected once
    /// those succeed, and the chain then carries forwarding instead of a terminal.
    #[must_use]
    pub fn without_shell(mut self) -> Self {
        self.open_shell = false;
        self
    }

    /// The same request with another deadline for each hop's machine work.
    ///
    /// Only the deadline changes; the keepalive stays what the policy already said. The
    /// window uses [`Self::with_connection_policy`] when a host or the preferences
    /// chose a value.
    #[must_use]
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.policy = self.policy.with_connect_timeout(timeout);
        self
    }

    /// The same chain with a resolved connection policy (R20).
    ///
    /// The keepalive and the deadline every hop uses come from this one value.
    #[must_use]
    pub fn with_connection_policy(mut self, policy: ConnectionPolicy) -> Self {
        self.policy = policy;
        self
    }
}

/// A jump attempt, from the first refusal or prompt through the target shell.
pub struct ChainSession {
    input_budget: shellune_core::io_budget::InputBudget,
    commands: UnboundedSender<Command>,
    events: crate::output::Receiver<ChainEvent>,
    trust: Arc<AnswerSlot>,
    proxy: Arc<AnswerSlot>,
    challenge: Arc<ChallengeSlot>,
    size: PtySize,
    closed: bool,
    /// Reference-counted transport keeping the chain worker, target SSH handle,
    /// intermediate jump hops, SFTP, transfers, forwards, and sibling multiplexed
    /// shells alive until the final holder drops (R10).
    transport: Option<SharedSshTransport>,
    /// Per-hop negotiated security telemetry captured from `Handler::kex_done` (R2).
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
    /// What the close could not confirm, in the order it happened (R7).
    close_notes: Vec<String>,
    files: Option<FileLink>,
    transfers: Option<TransferLink>,
    forwards: Option<ForwardLink>,
}

impl ChainSession {
    /// Starts the chain on a background thread.
    ///
    /// The call returns immediately. A cycle or a missing hop is reported as a
    /// failure event and does not dial. A ProxyCommand is reported as a
    /// confirmation and is not started until [`ChainSession::confirm_proxy`]
    /// accepts it.
    #[must_use]
    pub fn connect(request: ChainRequest) -> Self {
        let (commands, command_rx) = unbounded_channel();
        let (events_tx, events_rx) = crate::output::channel();
        let cancel = Cancel::new();
        let trust = Arc::new(AnswerSlot::new());
        let proxy = Arc::new(AnswerSlot::new());
        let challenge = Arc::new(ChallengeSlot::new());
        let (file_link, files) = sftp::channel();
        let (transfer_commands, transfer_command_rx) = unbounded_channel();
        let (transfer_events, transfer_event_rx) = unbounded_channel();
        let transfers = transfer::Wiring {
            commands: transfer_command_rx,
            events: transfer_events,
        };
        let (forward_link, forward_events, forward_gate) = forwarding::channel(commands.clone());
        // The X11 side of this attempt exists from the start: the target's handler has
        // to know it before the connection is made, because the server may open its
        // first `x11` channel the moment the request is accepted.
        let (x11_gate, x11_events) = X11Gate::channel(request.x11);
        let (agent_forward_gate, agent_forward_events) =
            AgentForwardGate::channel(request.forward_agent, agent::default_kind());
        let shell_requests = ShellRequestQueue::new();
        let size = request.size.clamped();
        let open_commands = commands.clone();
        let failure_sender = events_tx.clone();
        let negotiated = Arc::new(Mutex::new(Vec::<NegotiatedSecurity>::new()));
        let active_extra_shells = Arc::new(AtomicUsize::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = Arc::clone(&alive);
        let primary_released = Arc::new(AtomicBool::new(false));
        let attempt_primary_released = Arc::clone(&primary_released);
        let (weak_tx, weak_rx) = oneshot::channel::<Weak<SharedTransportInner>>();
        let attempt_negotiated = Arc::clone(&negotiated);
        let attempt_extra_shells = Arc::clone(&active_extra_shells);

        let worker_cancel = cancel.clone();
        let target = request
            .hosts
            .iter()
            .find(|host| host.id() == request.target)
            .map(|host| format!("{}@{}:{}", host.user(), host.address(), host.port().get()))
            .unwrap_or_else(|| "the chain target".to_owned());
        let worker_trust = Arc::clone(&trust);
        let worker_proxy = Arc::clone(&proxy);
        let worker_challenge = Arc::clone(&challenge);
        let attempt_cancel = cancel.clone();
        let worker = thread::Builder::new()
            .name("shellune-ssh-chain".to_owned())
            .spawn(move || {
                let transport_weak = weak_rx.blocking_recv().unwrap_or_else(|_| Weak::new());
                let attempt = Attempt {
                    events: events_tx,
                    trust: worker_trust,
                    proxy: worker_proxy,
                    challenge: worker_challenge,
                    cancel: attempt_cancel,
                    open_commands,
                    size,
                    policy: request.policy,
                    open_shell: request.open_shell,
                    probe_platform: request.probe_platform,
                    auth_challenge_timeout: request.auth_challenge_timeout,
                    x11: x11_gate,
                    agent_forward: agent_forward_gate,
                    shell_requests,
                    negotiated: attempt_negotiated,
                    active_extra_shells: attempt_extra_shells,
                    alive: Arc::clone(&worker_alive),
                    primary_released: attempt_primary_released,
                    transport_weak,
                };
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build();
                let Ok(runtime) = runtime else {
                    worker_alive.store(false, Ordering::SeqCst);
                    let _ = failure_sender.send(ChainEvent::Failed(ChainFailure::NotDialed {
                        host_id: request.target,
                        message: "the SSH runtime could not be started. Nothing was connected and no command was run.".to_owned(),
                    }));
                    return;
                };
                runtime.block_on(async move {
                    let running = run_chain(
                        request,
                        command_rx,
                        attempt,
                        files,
                        transfers,
                        forward_events,
                        forward_gate,
                        x11_events,
                        agent_forward_events,
                    );
                    tokio::pin!(running);
                    tokio::select! {
                        _ = &mut running => {},
                        _ = worker_cancel.cancelled() => {
                            if tokio::time::timeout(Duration::from_secs(1), &mut running).await.is_err() {
                                let _ = failure_sender.send(ChainEvent::Failed(ChainFailure::Cancelled { hop: None }));
                            }
                        }
                    }
                    worker_alive.store(false, Ordering::SeqCst);
                });
            })
            .expect("the SSH chain thread can be created");

        let transport = SharedSshTransport::new(Arc::new(SharedTransportInner::new(
            commands.clone(),
            cancel,
            Some(worker),
            target,
            CHAIN_CLOSE_ACK_TIMEOUT,
            "chained connection",
            Arc::clone(&negotiated),
            active_extra_shells,
            alive,
            primary_released,
        )));
        let _ = weak_tx.send(transport.downgrade());

        Self {
            input_budget: Default::default(),
            commands,
            events: events_rx,
            trust,
            proxy,
            challenge,
            size,
            closed: false,
            transport: Some(transport),
            negotiated,
            close_notes: Vec::new(),
            files: Some(file_link),
            transfers: Some(TransferLink::new(transfer_commands, transfer_event_rx)),
            forwards: Some(forward_link),
        }
    }

    /// Reference-counted handle to this chain's target SSH transport (R10).
    #[must_use]
    pub fn shared_transport(&self) -> Option<SharedSshTransport> {
        self.transport.clone()
    }

    /// Opens an additional multiplexed PTY shell channel on the target hop without
    /// re-dialing the jump chain (R10).
    ///
    /// # Errors
    ///
    /// Returns an error if the chain or its underlying transport is already closed.
    pub fn open_additional_shell(
        &self,
        size: PtySize,
        term: Option<&str>,
    ) -> Result<ShellSession, String> {
        let Some(transport) = self.transport.as_ref() else {
            return Err("the SSH connection is no longer open".to_owned());
        };
        transport.open_additional_shell(size, term)
    }

    /// Per-hop negotiated security telemetry captured from `Handler::kex_done` (R2).
    #[must_use]
    pub fn negotiated_security(&self) -> Vec<NegotiatedSecurity> {
        self.negotiated
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }

    /// Asks the target for a `direct-tcpip` channel to `host:port`, to be read and
    /// written as a byte stream (R6).
    ///
    /// The request waits for the chain: the target opens the channel once it is
    /// connected, with the trust and authentication the chain decided. Nothing
    /// listens on this computer for it. The stream ends when the far end closes the
    /// channel or the chain ends; dropping it closes the channel. It does not keep the
    /// chain open: [`Self::close`] ends the stream with the chain. See
    /// [`crate::direct`].
    ///
    /// # Errors
    ///
    /// Returns [`ForwardFailure::CarrierLost`](crate::ForwardFailure::CarrierLost) when
    /// the chain is already closed.
    pub fn open_direct_tcpip(
        &self,
        host: impl Into<String>,
        port: u16,
    ) -> Result<crate::DirectTcpOpening, crate::ForwardFailure> {
        if self.closed {
            return Err(crate::ForwardFailure::CarrierLost);
        }
        crate::DirectTcpOpening::request(&self.commands, host, port)
    }

    /// Takes the forwarding side of the target connection, once.
    pub fn take_forward_link(&mut self) -> Option<ForwardLink> {
        self.forwards.take()
    }

    /// Takes the browsable side of the target connection, once.
    pub fn take_file_link(&mut self) -> Option<FileLink> {
        self.files.take()
    }

    /// Takes the transfer side of the target connection, once.
    pub fn take_transfer_link(&mut self) -> Option<TransferLink> {
        self.transfers.take()
    }

    /// Answers the trust question for one hop.
    ///
    /// False means that hop is not asking: it is the wrong node, the question
    /// already ended, or the attempt was closed. A caller that stores a trust
    /// record must check the result, because a false answer was not used.
    #[must_use]
    pub fn answer_host_key(&mut self, host_id: HostId, accept: bool) -> bool {
        if self.closed {
            return false;
        }
        self.trust.answer(host_id, accept)
    }

    /// Confirms or refuses the ProxyCommand for one hop.
    ///
    /// False means the command was not started by this call. Refusing, or
    /// answering a hop that is not waiting, does not start a process.
    #[must_use]
    pub fn confirm_proxy(&mut self, host_id: HostId, allow: bool) -> bool {
        if self.closed {
            return false;
        }
        self.proxy.answer(host_id, allow)
    }

    /// Answers or cancels (`None`) an open `keyboard-interactive` prompt for one hop.
    #[must_use]
    pub fn answer_auth_challenge(
        &mut self,
        host_id: HostId,
        responses: Option<Vec<SecretString>>,
    ) -> bool {
        if self.closed {
            return false;
        }
        self.challenge.answer(Some(host_id), responses)
    }

    /// Sends bytes to the target shell.
    ///
    /// # Errors
    ///
    /// Returns the reason when the chain thread is gone.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.try_write(bytes)? {
            Ok(())
        } else {
            Err("terminal input buffer is full; input was not sent".to_owned())
        }
    }

    /// Queues input without blocking. `Ok(false)` means the entire write was refused.
    pub fn try_write(&mut self, bytes: &[u8]) -> Result<bool, String> {
        if self.closed || self.commands.is_closed() {
            return Err("the SSH connection is no longer open".to_owned());
        }
        if bytes.is_empty() {
            return Ok(true);
        }
        let Some(chunk) = self.input_budget.reserve(bytes) else {
            return Ok(false);
        };
        self.commands
            .send(Command::Write(chunk))
            .map(|()| true)
            .map_err(|_| "the SSH connection is no longer open".to_owned())
    }

    /// Tells the target shell the window changed size.
    ///
    /// # Errors
    ///
    /// Returns the reason when the chain thread is gone.
    pub fn resize(&mut self, size: PtySize) -> Result<(), String> {
        let size = size.clamped();
        if size == self.size {
            return Ok(());
        }
        self.size = size;
        self.commands
            .send(Command::Resize(size))
            .map_err(|_| "the SSH connection is no longer open".to_owned())
    }

    /// The next event, if one has already arrived.
    pub fn try_event(&mut self) -> Option<ChainEvent> {
        self.events.try_recv().ok()
    }

    /// A wakeup for the terminal pane consuming this session's events.
    pub fn output_ready(&self) -> crate::OutputReady {
        self.events.output_ready()
    }

    /// Every event that arrived since the last call.
    pub fn drain(&mut self) -> Vec<ChainEvent> {
        self.events.drain()
    }

    /// The size the target shell was last told about.
    #[must_use]
    pub fn size(&self) -> PtySize {
        self.size
    }

    /// Stops the primary shell (and the entire chain when no sibling shells or
    /// [`SharedSshTransport`] holders remain).
    ///
    /// A trust or ProxyCommand question that was open stops being answerable
    /// as part of the same call.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(transport) = self.transport.as_ref() {
            // Publish cancel BEFORE dropping open prompt slots when this is the
            // final holder so a waiting hop observes cancellation instead of an
            // undecided identity. Also mark the primary transport released before
            // taking/dropping it so the worker's holder check never suffers an
            // off-by-one strong_count race.
            transport.fire_stop_if_unique();
            transport.mark_primary_released();
        }
        // Close only the primary shell; if sibling shells or SharedSshTransport
        // holders remain, the underlying chain stays alive.
        let _ = self.commands.send(Command::ClosePrimaryShell);
        self.trust.close();
        self.proxy.close();
        self.challenge.close();
        if let Some(transport) = self.transport.take() {
            self.close_notes.extend(transport.release());
        }
    }

    /// What the close could not confirm, in the order it happened (R7).
    ///
    /// Empty means the worker ended inside the bound: every hop's disconnect ran
    /// its course. Anything else is written here rather than hidden behind a
    /// close that looks clean.
    #[must_use]
    pub fn close_notes(&self) -> &[String] {
        &self.close_notes
    }

    /// Whether [`ChainSession::close`] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Opens one session channel on the target that runs one command, for the batch
    /// runner (R19).
    ///
    /// It is the same channel the SCP copy asks for, opened by the loop that owns the
    /// target's connection, so a batch step on a jump chain uses exactly the trust and
    /// authentication the chain already decided.
    pub(crate) fn open_exec(
        &mut self,
        command: String,
    ) -> Result<oneshot::Receiver<Result<Channel<client::Msg>, ChannelFailure>>, String> {
        if self.closed {
            return Err("the chain is already closed".to_owned());
        }
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Exec { command, reply })
            .map_err(|_| "the connection is gone".to_owned())?;
        Ok(answer)
    }
}

impl Drop for ChainSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// One outstanding yes/no question.
///
/// Only the hop that installed the question can be answered. Closing the slot
/// drops the sender, so a waiting hop sees "no answer" and a later call returns
/// false instead of accepting a node that has already moved on.
struct AnswerSlot {
    current: Mutex<Option<PendingAnswer>>,
}

struct PendingAnswer {
    host_id: HostId,
    reply: oneshot::Sender<bool>,
}

impl AnswerSlot {
    fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    fn answer(&self, host_id: HostId, accept: bool) -> bool {
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(pending) = slot.as_ref() else {
            return false;
        };
        if pending.host_id != host_id {
            return false;
        }
        let pending = slot.take().expect("the pending answer was just checked");
        pending.reply.send(accept).is_ok()
    }

    fn close(&self) {
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = None;
    }

    fn install(&self, host_id: HostId, reply: oneshot::Sender<bool>) {
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = Some(PendingAnswer { host_id, reply });
    }

    fn clear_if(&self, host_id: HostId) {
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if slot
            .as_ref()
            .is_some_and(|pending| pending.host_id == host_id)
        {
            *slot = None;
        }
    }
}

#[derive(Debug)]
struct PlannedHop {
    location: HopLocation,
    auth: AuthMethod,
    known: KnownHostKeys,
    security_profile: SshSecurityProfile,
    proxy_template: Option<String>,
    /// The connection's proxy, set on the first hop only (R5, [`ConnectionProxy`]).
    proxy: Option<ProxyConfig>,
    /// The proxy user's password, when the caller supplied one.
    proxy_secret: Option<SecretString>,
}

struct LiveHop {
    location: HopLocation,
    handle: client::Handle<HopHandler>,
    proxy: Option<ProxyProcess>,
    bridge: Option<tokio::task::JoinHandle<()>>,
    /// Set by this hop's handler when its own SSH connection ends.
    lost: watch::Receiver<Option<String>>,
    /// Cache completion so a finished russh handle is never polled twice.
    ended: bool,
}

struct HopHandler {
    location: HopLocation,
    known: KnownHostKeys,
    events: crate::output::Sender<ChainEvent>,
    trust: Arc<AnswerSlot>,
    cancel: Cancel,
    progress: Arc<HandshakeProgress>,
    recorded: Arc<Mutex<Option<ConnectError>>>,
    gate: std::sync::Arc<forwarding::ForwardGate>,
    /// Where this hop's `x11` channels are bridged. A hop in front of the target gets
    /// a gate that refuses them.
    x11: Arc<X11Gate>,
    /// Where this hop's `auth-agent@openssh.com` channels are bridged. Every intermediate
    /// jump hop and every disabled target gets a rejecting gate.
    agent_forward: Arc<AgentForwardGate>,
    /// Ordered shell channel request queue so X11 and agent replies never collide.
    shell_requests: Arc<ShellRequestQueue>,
    /// Shared per-hop negotiated security list populated on `kex_done` (R2).
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
}

impl HopHandler {
    fn record(&self, error: ConnectError) {
        if let Ok(mut slot) = self.recorded.lock() {
            *slot = Some(error);
        }
    }
}

impl Handler for HopHandler {
    type Error = ConnectError;

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        names: &russh::Names,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let hop_label = self.location.to_string();
        let entry = NegotiatedSecurity::from_kex_names(hop_label.clone(), names);
        if let Ok(mut list) = self.negotiated.lock() {
            if let Some(existing) = list.iter_mut().find(|item| item.hop_label == hop_label) {
                let preserved_auth = existing.auth_method.clone();
                *existing = NegotiatedSecurity {
                    auth_method: preserved_auth,
                    ..entry
                };
            } else {
                list.push(entry);
            }
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // The identity is known, so the machine part of this hop is over.
        self.progress.set(HandshakeStage::UserDecided);
        let Some(presented) = PresentedKey::from_server_key(server_public_key) else {
            self.record(ConnectError::HostKeyUnsupported {
                reason: "the presented key has no SHA256 fingerprint".to_owned(),
            });
            return Ok(false);
        };
        match self.known.verdict(&presented) {
            HostKeyVerdict::Trusted => Ok(true),
            HostKeyVerdict::Changed {
                stored_fingerprint, ..
            } => {
                self.record(ConnectError::HostKeyChanged {
                    stored: stored_fingerprint,
                    presented,
                });
                Ok(false)
            }
            HostKeyVerdict::Unknown | HostKeyVerdict::AdditionalAlgorithm { .. } => {
                self.ask_trust(presented).await
            }
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        forwarding::open_inbound(
            &self.gate,
            channel,
            connected_address,
            connected_port,
            reply,
        )
        .await;
        Ok(())
    }

    /// A server opened an `x11` channel for a remote program.
    ///
    /// Only the target's gate has a display to bridge to, so a jump host's channel is
    /// refused instead of being sent to this machine's X server.
    async fn server_channel_open_x11(
        &mut self,
        channel: Channel<client::Msg>,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.x11.open_inbound(channel, reply).await;
        Ok(())
    }

    /// A server opened an `auth-agent@openssh.com` channel.
    ///
    /// Explicitly overridden so russh's default `accept()` is never used. Every
    /// intermediate jump hop and every target without explicit `forward_agent`
    /// rejects the channel with `AdministrativelyProhibited`.
    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<client::Msg>,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.agent_forward.open_inbound(channel, reply).await;
        Ok(())
    }

    /// The server accepted a channel request. The order of the answers is the order of
    /// the requests, routed by [`ShellRequestQueue`].
    async fn channel_success(
        &mut self,
        channel: russh::ChannelId,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        match self.shell_requests.pop_for(channel.number()) {
            Some(ShellRequest::AgentForward) => self.agent_forward.on_channel_reply(true),
            Some(ShellRequest::Pty | ShellRequest::X11 | ShellRequest::Shell) | None => {
                self.x11.on_channel_reply(channel.number(), true);
            }
        }
        Ok(())
    }

    /// The server refused a channel request, routed by [`ShellRequestQueue`].
    async fn channel_failure(
        &mut self,
        channel: russh::ChannelId,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        match self.shell_requests.pop_for(channel.number()) {
            Some(ShellRequest::AgentForward) => self.agent_forward.on_channel_reply(false),
            Some(ShellRequest::Pty | ShellRequest::X11 | ShellRequest::Shell) | None => {
                self.x11.on_channel_reply(channel.number(), false);
            }
        }
        Ok(())
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        self.gate.mark_lost(&reason);
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => Ok(()),
            client::DisconnectReason::Error(error) => Err(error),
        }
    }
}

impl HopHandler {
    async fn ask_trust(&mut self, presented: PresentedKey) -> Result<bool, ConnectError> {
        self.progress.set(HandshakeStage::WaitingForUser);
        let (sender, receiver) = oneshot::channel();
        self.trust.install(self.location.host_id, sender);
        let prompt = HostKeyPrompt {
            host: self.location.address.clone(),
            port: self.location.port,
            presented: presented.clone(),
        };
        if self
            .events
            .send(ChainEvent::HostKeyPrompt {
                hop: self.location.clone(),
                prompt,
            })
            .is_err()
        {
            self.trust.clear_if(self.location.host_id);
            self.record(ConnectError::HostKeyUndecided { presented });
            return Ok(false);
        }
        let decision = {
            let cancel = self.cancel.clone();
            tokio::select! {
                answer = receiver => answer.ok(),
                _ = cancel.cancelled() => None,
            }
        };
        self.trust.clear_if(self.location.host_id);
        self.progress.set(HandshakeStage::UserDecided);
        // No answer means the question was closed. Mark the attempt cancelled
        // before the handshake failure is classified, and do not accept the key.
        if self.cancel.is_cancelled() || decision.is_none() {
            self.cancel.fire();
            return Ok(false);
        }
        if decision == Some(false) {
            self.record(ConnectError::HostKeyRejected { presented });
            return Ok(false);
        }
        Ok(true)
    }
}

/// The channels and deadlines one attempt shares across its hops.
struct Attempt {
    events: crate::output::Sender<ChainEvent>,
    trust: Arc<AnswerSlot>,
    proxy: Arc<AnswerSlot>,
    challenge: Arc<ChallengeSlot>,
    cancel: Cancel,
    open_commands: UnboundedSender<Command>,
    size: PtySize,
    /// Keepalive and deadline every hop of this attempt uses (R20).
    policy: ConnectionPolicy,
    open_shell: bool,
    /// Whether the target is asked which system it runs.
    probe_platform: bool,
    /// Timeout for one `keyboard-interactive` prompt.
    auth_challenge_timeout: Duration,
    /// The target's X11 forwarding, shared with its handler.
    x11: Arc<X11Gate>,
    /// The target's SSH agent forwarding gate, shared with its handler.
    agent_forward: Arc<AgentForwardGate>,
    /// Ordered shell channel request queue for the target hop.
    shell_requests: Arc<ShellRequestQueue>,
    /// Shared per-hop negotiated security telemetry.
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
    /// Number of additional multiplexed shells currently running on the target hop.
    active_extra_shells: Arc<AtomicUsize>,
    /// Whether the target transport is still accepting commands/channels.
    alive: Arc<AtomicBool>,
    /// Set to `true` before the primary [`ChainSession`] releases its transport handle.
    primary_released: Arc<AtomicBool>,
    /// Weak reference to [`SharedTransportInner`] for lifecycle reference counting.
    transport_weak: Weak<SharedTransportInner>,
}

#[allow(clippy::too_many_arguments)]
async fn run_chain(
    request: ChainRequest,
    mut commands: UnboundedReceiver<Command>,
    attempt: Attempt,
    files: sftp::Wiring,
    transfers: transfer::Wiring,
    forwards: tokio::sync::mpsc::UnboundedSender<forwarding::ForwardEvent>,
    gate: Arc<forwarding::ForwardGate>,
    x11_events: UnboundedReceiver<X11Notice>,
    agent_forward_events: UnboundedReceiver<AgentForwardStatus>,
) {
    let result = connect_chain(
        request,
        &mut commands,
        &attempt,
        files,
        transfers,
        forwards,
        gate,
        x11_events,
        agent_forward_events,
    )
    .await;
    // Whatever ended the attempt, no bridge may stay open once it is over: closing
    // stops accepting new `x11` or agent channels before the open ones are dropped.
    attempt.x11.close();
    attempt.agent_forward.close();
    if let Err(error) = result {
        let _ = attempt.events.send(ChainEvent::Failed(error));
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_chain(
    request: ChainRequest,
    commands: &mut UnboundedReceiver<Command>,
    attempt: &Attempt,
    files: sftp::Wiring,
    transfers: transfer::Wiring,
    forwards: tokio::sync::mpsc::UnboundedSender<forwarding::ForwardEvent>,
    gate: Arc<forwarding::ForwardGate>,
    mut x11_events: UnboundedReceiver<X11Notice>,
    mut agent_forward_events: UnboundedReceiver<AgentForwardStatus>,
) -> Result<(), ChainFailure> {
    let cancel = &attempt.cancel;
    let planned = plan_chain(
        &request.hosts,
        request.target,
        request.auth,
        request.security_profile,
    )?;
    let count = planned.len();
    let mut live = Vec::with_capacity(count);
    for (index, hop) in planned.into_iter().enumerate() {
        if cancel.is_cancelled() {
            let current = hop.location.clone();
            cleanup(&mut live).await;
            return Err(ChainFailure::Cancelled {
                hop: Some(Box::new(current)),
            });
        }
        let is_target = index + 1 == count;
        let hop_gate = if is_target {
            Arc::clone(&gate)
        } else {
            forwarding::ForwardGate::reject_all()
        };
        let hop_x11 = if is_target {
            Arc::clone(&attempt.x11)
        } else {
            X11Gate::rejecting()
        };
        // Security boundary (R1): intermediate jump hops ALWAYS receive a rejecting
        // agent gate even when the final target has forward_agent enabled.
        let hop_agent_forward = if is_target {
            Arc::clone(&attempt.agent_forward)
        } else {
            AgentForwardGate::rejecting()
        };
        let hop_shell_requests = if is_target {
            Arc::clone(&attempt.shell_requests)
        } else {
            ShellRequestQueue::new()
        };
        let opened = match open_hop(
            hop,
            index > 0,
            live.last_mut(),
            attempt,
            hop_gate,
            hop_x11,
            hop_agent_forward,
            hop_shell_requests,
        )
        .await
        {
            Ok(opened) => opened,
            Err(error) => {
                cleanup(&mut live).await;
                return Err(error);
            }
        };
        if is_target {
            let result = drive_shell(
                &mut live,
                opened,
                commands,
                attempt,
                files,
                transfers,
                forwards,
                gate,
                &mut x11_events,
                &mut agent_forward_events,
            )
            .await;
            cleanup(&mut live).await;
            return result;
        }
        live.push(opened);
    }
    cleanup(&mut live).await;
    Err(ChainFailure::NotDialed {
        host_id: request.target,
        message: "the jump chain was empty, so nothing was connected and no command was run."
            .to_owned(),
    })
}

fn plan_chain(
    hosts: &[HostConfig],
    target: HostId,
    auth: Vec<HopAuth>,
    default_profile: SshSecurityProfile,
) -> Result<Vec<PlannedHop>, ChainFailure> {
    if let Some(fault) = connection_jump_fault(hosts, target) {
        return Err(ChainFailure::NotDialed {
            host_id: target,
            message: fault.message().to_owned(),
        });
    }
    let by_id: HashMap<HostId, &HostConfig> = hosts.iter().map(|host| (host.id(), host)).collect();
    let mut order = Vec::new();
    let mut stack = Vec::new();
    expand_chain(target, &by_id, &mut order, &mut stack).map_err(|message| {
        ChainFailure::NotDialed {
            host_id: target,
            message,
        }
    })?;

    // One host never has two ways out. HostConfig already refuses this on the way in;
    // the plan refuses it again so no dial ever has to choose between them.
    if let Some(host) = order
        .iter()
        .filter_map(|id| by_id.get(id))
        .find(|host| host.proxy().is_some() && host.proxy_command().is_some())
    {
        return Err(ChainFailure::NotDialed {
            host_id: host.id(),
            message: format!(
                "\"{}\" has both a proxy and a ProxyCommand. Keep one way to reach it and remove the other before connecting. Nothing was connected and no command was run.",
                host.name()
            ),
        });
    }
    // The target's proxy, or else the first hop's own, carries the first dial (R5).
    let route = resolve_connection_proxy(target, &by_id, &order);
    if let (Some(owner), Some(first)) = (route.owner, order.first().copied())
        && let (Some(owner_host), Some(first_host)) = (by_id.get(&owner), by_id.get(&first))
        && first_host.proxy_command().is_some()
    {
        return Err(ChainFailure::NotDialed {
            host_id: owner,
            message: format!(
                "\"{}\" leaves this machine through a proxy, but its first hop \"{}\" uses a ProxyCommand. Keep one way to reach the first hop and remove the other before connecting. Nothing was connected and no command was run.",
                owner_host.name(),
                first_host.name()
            ),
        });
    }

    let mut credentials = HashMap::new();
    for entry in auth {
        if credentials.contains_key(&entry.host_id) {
            return Err(ChainFailure::NotDialed {
                host_id: entry.host_id,
                message: format!(
                    "host {} was given two credential sets. Keep one before connecting. Nothing was connected and no command was run.",
                    entry.host_id
                ),
            });
        }
        credentials.insert(entry.host_id, entry);
    }
    // The proxy password belongs to the host whose proxy is used; it signs in for the
    // first hop, whichever host that is. Every other proxy password is dropped unused.
    let owner_secret = route
        .owner
        .and_then(|owner| credentials.get_mut(&owner))
        .and_then(|entry| entry.proxy_secret.take());
    let owner_proxy = route
        .owner
        .and_then(|owner| by_id.get(&owner))
        .and_then(|host| host.proxy().cloned());
    let mut first_hop_proxy = Some((owner_proxy, owner_secret));

    let mut planned = Vec::with_capacity(order.len());
    for (index, id) in order.into_iter().enumerate() {
        let Some(host) = by_id.get(&id) else {
            return Err(ChainFailure::NotDialed {
                host_id: target,
                message: format!(
                    "host {id} is not saved, so it cannot be connected. Nothing was connected and no command was run."
                ),
            });
        };
        if !host.jumps().is_empty() && host.proxy_command().is_some() {
            return Err(ChainFailure::NotDialed {
                host_id: host.id(),
                message: format!(
                    "\"{}\" has both a jump chain and a ProxyCommand. Keep one way to reach it and remove the other before connecting. Nothing was connected and no command was run.",
                    host.name()
                ),
            });
        }
        let Some(entry) = credentials.remove(&id) else {
            return Err(ChainFailure::NotDialed {
                host_id: host.id(),
                message: format!(
                    "\"{}\" ({}) needs credentials before it can be connected. Nothing was connected and no command was run.",
                    host.name(),
                    host.target()
                ),
            });
        };
        let known = entry.effective_known_keys();
        let security_profile = entry
            .security_profile
            .or_else(|| host.security_profile())
            .unwrap_or(default_profile);
        // Only the first hop is dialled from this machine, so only it carries a proxy.
        let (proxy, proxy_secret) = first_hop_proxy.take().unwrap_or((None, None));
        planned.push(PlannedHop {
            location: locate(host, index),
            auth: entry.auth,
            known,
            security_profile,
            proxy_template: host.proxy_command().map(str::to_owned),
            proxy,
            proxy_secret,
        });
    }
    Ok(planned)
}

/// Which saved proxy a connection to one host leaves this machine through (R5).
///
/// Only the first TCP dial of a connection is made from this machine: the target
/// itself when it has no jumps, otherwise the first jump host. So a connection
/// uses at most one proxy, chosen like this:
///
/// 1. The proxy of the host being connected (the chain's final target) wins. It
///    carries the first dial even when that dial is to a jump host, so target
///    `web` (proxy P, jumps `[bastion]`) runs P, then `bastion`, then `web`.
/// 2. Otherwise the first jump host's own proxy is used.
///
/// When the first jump host names the same proxy as the target, that one proxy is
/// used. When it names a different one, the target's wins: the host the user is
/// connecting to decides how the connection leaves this machine.
///
/// The password for the proxy is the `proxy_secret` of the [`HopAuth`] of the
/// `owner` host; read it from the vault for that host only. A proxy on any other
/// host in the chain is reached from inside the chain, not from this machine. It is
/// not used and does not stop the connection. Those hosts are listed in `ignored`
/// so the interface can mention it once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectionProxy {
    /// The host whose proxy setting, and proxy password, the connection uses.
    pub owner: Option<HostId>,
    /// The first hop, the one dialled through the proxy.
    pub first_hop: Option<HostId>,
    /// Hosts in the chain whose proxy differs from the one used and is ignored.
    pub ignored: Vec<HostId>,
}

/// Resolves the proxy a connection to `target` uses, as [`ConnectionProxy`] explains.
///
/// A chain that cannot be built (a loop or a missing host) has no proxy; the
/// connection itself is refused before anything is dialled.
#[must_use]
pub fn connection_proxy(hosts: &[HostConfig], target: HostId) -> ConnectionProxy {
    let by_id: HashMap<HostId, &HostConfig> = hosts.iter().map(|host| (host.id(), host)).collect();
    let mut order = Vec::new();
    let mut stack = Vec::new();
    if expand_chain(target, &by_id, &mut order, &mut stack).is_err() {
        return ConnectionProxy::default();
    }
    resolve_connection_proxy(target, &by_id, &order)
}

fn resolve_connection_proxy(
    target: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
    order: &[HostId],
) -> ConnectionProxy {
    let first_hop = order.first().copied();
    let has_proxy = |id: &HostId| by_id.get(id).is_some_and(|host| host.proxy().is_some());
    // The target's own proxy first, then the first hop's (see ConnectionProxy).
    let owner = [Some(target), first_hop]
        .into_iter()
        .flatten()
        .find(|id| has_proxy(id));
    let used = owner
        .and_then(|id| by_id.get(&id))
        .and_then(|host| host.proxy());
    let ignored = order
        .iter()
        .copied()
        .filter(|id| Some(*id) != owner)
        .filter(|id| {
            by_id
                .get(id)
                .and_then(|host| host.proxy())
                .is_some_and(|proxy| Some(proxy) != used)
        })
        .collect();
    ConnectionProxy {
        owner,
        first_hop,
        ignored,
    }
}

fn expand_chain(
    id: HostId,
    by_id: &HashMap<HostId, &HostConfig>,
    out: &mut Vec<HostId>,
    stack: &mut Vec<HostId>,
) -> Result<(), String> {
    if out.contains(&id) {
        return Ok(());
    }
    if stack.contains(&id) {
        return Err(
            "the jump chain loops. Remove the hop that returns to an earlier host before connecting. Nothing was connected and no command was run."
                .to_owned(),
        );
    }
    let Some(host) = by_id.get(&id) else {
        return Err(format!(
            "host {id} is not saved, so it cannot be connected. Nothing was connected and no command was run."
        ));
    };
    stack.push(id);
    for hop in host.jumps() {
        expand_chain(*hop, by_id, out, stack)?;
    }
    stack.pop();
    if !out.contains(&id) {
        out.push(id);
    }
    Ok(())
}

fn locate(host: &HostConfig, index: usize) -> HopLocation {
    HopLocation {
        host_id: host.id(),
        index,
        name: host.name().to_owned(),
        address: host.address().to_owned(),
        port: host.port().get(),
        user: host.user().to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_hop(
    hop: PlannedHop,
    has_previous: bool,
    previous: Option<&mut LiveHop>,
    attempt: &Attempt,
    gate: Arc<forwarding::ForwardGate>,
    x11: Arc<X11Gate>,
    agent_forward: Arc<AgentForwardGate>,
    shell_requests: Arc<ShellRequestQueue>,
) -> Result<LiveHop, ChainFailure> {
    let events = &attempt.events;
    let trust = &attempt.trust;
    let proxy_slot = &attempt.proxy;
    let cancel = &attempt.cancel;
    let timeout = attempt.policy.connect_timeout();
    let location = hop.location.clone();
    if events
        .send(ChainEvent::HopStarted(location.clone()))
        .is_err()
    {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(location)),
        });
    }
    let expanded = hop.proxy_template.as_ref().map(|template| {
        transport::expand_proxy_command(template, &location.address, location.port, &location.user)
    });
    if let Some(command) = expanded.as_deref() {
        confirm_proxy(proxy_slot, cancel, &location, command, events).await?;
    }
    if cancel.is_cancelled() {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(location)),
        });
    }

    let material = Material::resolve(hop.auth)
        .await
        .map_err(|error| ChainFailure::Hop {
            hop: Box::new(location.clone()),
            error: Box::new(error),
        })?;

    let opened = match open_ingress(
        &location,
        expanded.as_deref(),
        hop.proxy.as_ref(),
        hop.proxy_secret.as_ref(),
        has_previous,
        previous,
        cancel,
        timeout,
    )
    .await
    {
        Ok(opened) => opened,
        Err(error) => return Err(error),
    };

    let recorded = Arc::new(Mutex::new(None));
    let progress = Arc::new(HandshakeProgress::default());
    let lost = gate.subscribe_lost();
    let hop_profile = hop.security_profile;
    let handler = HopHandler {
        location: location.clone(),
        known: hop.known,
        events: events.clone(),
        trust: Arc::clone(trust),
        cancel: cancel.clone(),
        progress: Arc::clone(&progress),
        recorded: Arc::clone(&recorded),
        gate,
        x11,
        agent_forward,
        shell_requests,
        negotiated: Arc::clone(&attempt.negotiated),
    };
    // The same mapping a direct session uses, so a hop and a direct connection cannot
    // probe differently (R2, R20).
    let config = Arc::new(security::client_config_with_profile(
        &attempt.policy,
        hop_profile,
    ));
    let stream = opened.stream;
    let dial = finish_dial(
        client::connect_stream(config, stream, handler),
        &progress,
        timeout,
    );
    tokio::pin!(dial);
    let outcome = tokio::select! {
        result = dial.as_mut() => DialEnd::Finished(result),
        _ = cancel.cancelled() => DialEnd::Cancelled,
    };
    let mut handle = match outcome {
        DialEnd::Cancelled => {
            drop_ingress(opened.proxy, opened.bridge).await;
            return Err(ChainFailure::Cancelled {
                hop: Some(Box::new(location)),
            });
        }
        DialEnd::Finished(Ok(handle)) => handle,
        DialEnd::Finished(Err(failure)) => {
            let error = match failure {
                DialFailure::Timeout => ConnectError::TimedOut {
                    target: location.target(),
                },
                DialFailure::Attempt(error) => {
                    if let Some(recorded_error) = take_recorded(&recorded) {
                        recorded_error
                    } else if hop_profile == SshSecurityProfile::StrictPostQuantum
                        && security::is_strict_pq_negotiation_failure(&error)
                    {
                        ConnectError::StrictPostQuantumRequired {
                            reason: error.to_string(),
                        }
                    } else {
                        error
                    }
                }
            };
            drop_ingress(opened.proxy, opened.bridge).await;
            if cancel.is_cancelled() {
                return Err(ChainFailure::Cancelled {
                    hop: Some(Box::new(location)),
                });
            }
            return Err(ChainFailure::Hop {
                hop: Box::new(location),
                error: Box::new(error),
            });
        }
    };
    if cancel.is_cancelled() {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
        drop_ingress(opened.proxy, opened.bridge).await;
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(location)),
        });
    }
    let challenge_events = events.clone();
    let challenge_hop = location.clone();
    let challenge_ctx = ChallengeContext {
        slot: Arc::clone(&attempt.challenge),
        host_id: Some(location.host_id),
        emit: Box::new(move |challenge| {
            challenge_events
                .send(ChainEvent::AuthChallenge {
                    hop: challenge_hop.clone(),
                    challenge,
                })
                .is_ok()
        }),
        cancel: cancel.clone(),
        timeout: attempt.auth_challenge_timeout,
    };
    let auth_method_label =
        match authenticate(&mut handle, &location.user, material, &challenge_ctx).await {
            Ok(label) => label,
            Err(error) => {
                let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                drop_ingress(opened.proxy, opened.bridge).await;
                if cancel.is_cancelled() {
                    return Err(ChainFailure::Cancelled {
                        hop: Some(Box::new(location)),
                    });
                }
                return Err(ChainFailure::Hop {
                    hop: Box::new(location),
                    error: Box::new(error),
                });
            }
        };
    let hop_label = location.to_string();
    if let Ok(mut list) = attempt.negotiated.lock()
        && let Some(entry) = list.iter_mut().find(|item| item.hop_label == hop_label)
    {
        entry.auth_method = Some(auth_method_label);
    }
    if events.send(ChainEvent::HopReady(location.clone())).is_err() {
        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
        drop_ingress(opened.proxy, opened.bridge).await;
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(location)),
        });
    }
    Ok(LiveHop {
        location,
        handle,
        proxy: opened.proxy,
        bridge: opened.bridge,
        lost,
        ended: false,
    })
}

enum DialEnd<T> {
    Finished(T),
    Cancelled,
}

struct OpenedIngress {
    stream: IoStream,
    proxy: Option<ProxyProcess>,
    bridge: Option<tokio::task::JoinHandle<()>>,
}

async fn drop_ingress(proxy: Option<ProxyProcess>, bridge: Option<tokio::task::JoinHandle<()>>) {
    if let Some(bridge) = bridge {
        bridge.abort();
    }
    if let Some(proxy) = proxy {
        proxy.shutdown().await;
    }
}

async fn confirm_proxy(
    slot: &AnswerSlot,
    cancel: &Cancel,
    hop: &HopLocation,
    command: &str,
    events: &crate::output::Sender<ChainEvent>,
) -> Result<(), ChainFailure> {
    if cancel.is_cancelled() {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(hop.clone())),
        });
    }
    let (sender, receiver) = oneshot::channel();
    slot.install(hop.host_id, sender);
    if events
        .send(ChainEvent::ProxyConfirmation {
            hop: hop.clone(),
            command: command.to_owned(),
        })
        .is_err()
    {
        slot.clear_if(hop.host_id);
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(hop.clone())),
        });
    }
    let decision = tokio::select! {
        answer = receiver => answer.ok(),
        _ = cancel.cancelled() => None,
    };
    slot.clear_if(hop.host_id);
    if cancel.is_cancelled() || decision.is_none() {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(hop.clone())),
        });
    }
    if decision == Some(false) {
        return Err(ChainFailure::ProxyNotConfirmed {
            hop: Box::new(hop.clone()),
            command: command.to_owned(),
        });
    }
    // Confirmed, but a close that won the race must still not start the process.
    if cancel.is_cancelled() {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(hop.clone())),
        });
    }
    Ok(())
}

/// Opens the byte pipe one hop's SSH handshake runs on.
///
/// A confirmed ProxyCommand wins; a hop after the first is reached through the
/// previous hop's direct-tcpip channel; the first hop is dialled directly, or through
/// the connection's proxy when one applies (R5). The plan gives that proxy to the
/// first hop only: later hops are reached from inside the chain.
#[allow(clippy::too_many_arguments)]
async fn open_ingress(
    location: &HopLocation,
    proxy_command: Option<&str>,
    proxy_config: Option<&ProxyConfig>,
    proxy_secret: Option<&SecretString>,
    has_previous: bool,
    previous: Option<&mut LiveHop>,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<OpenedIngress, ChainFailure> {
    if cancel.is_cancelled() {
        return Err(ChainFailure::Cancelled {
            hop: Some(Box::new(location.clone())),
        });
    }
    if let Some(command) = proxy_command {
        let (process, stream) =
            transport::spawn_proxy(command)
                .await
                .map_err(|error| ChainFailure::Hop {
                    hop: Box::new(location.clone()),
                    error: Box::new(error),
                })?;
        if cancel.is_cancelled() {
            process.shutdown().await;
            return Err(ChainFailure::Cancelled {
                hop: Some(Box::new(location.clone())),
            });
        }
        return Ok(OpenedIngress {
            stream,
            proxy: Some(process),
            bridge: None,
        });
    }
    if has_previous {
        let Some(previous) = previous else {
            return Err(ChainFailure::Hop {
                hop: Box::new(location.clone()),
                error: Box::new(ConnectError::Unreachable {
                    reason: "the previous hop is gone, so this hop was not dialled".to_owned(),
                }),
            });
        };
        let open = previous.handle.channel_open_direct_tcpip(
            location.address.clone(),
            u32::from(location.port),
            "127.0.0.1",
            0,
        );
        tokio::pin!(open);
        let channel = tokio::select! {
            result = open.as_mut() => result,
            _ = tokio::time::sleep(timeout) => {
                return Err(ChainFailure::Hop {
                    hop: Box::new(location.clone()),
                    error: Box::new(ConnectError::TimedOut { target: location.target() }),
                });
            }
            _ = cancel.cancelled() => {
                return Err(ChainFailure::Cancelled { hop: Some(Box::new(location.clone())) });
            }
        };
        let channel = channel.map_err(|error| ChainFailure::Hop {
            hop: Box::new(location.clone()),
            error: Box::new(ConnectError::Unreachable {
                reason: format!(
                    "the previous hop could not open a channel to {}: {error}",
                    location.target()
                ),
            }),
        })?;
        let (stream, bridge) = transport::bridge_channel(channel, cancel.clone());
        return Ok(OpenedIngress {
            stream,
            proxy: None,
            bridge: Some(bridge),
        });
    }

    if let Some(config) = proxy_config {
        let stream = proxy::open_tunnel(
            config,
            proxy_secret,
            &location.address,
            location.port,
            timeout,
            cancel,
        )
        .await
        .map_err(|error| {
            if cancel.is_cancelled() {
                ChainFailure::Cancelled {
                    hop: Some(Box::new(location.clone())),
                }
            } else {
                ChainFailure::Hop {
                    hop: Box::new(location.clone()),
                    error: Box::new(error),
                }
            }
        })?;
        let (stream, bridge) = transport::bridge_tcp(stream, cancel.clone());
        return Ok(OpenedIngress {
            stream,
            proxy: None,
            bridge: Some(bridge),
        });
    }

    let connect = tokio::net::TcpStream::connect((location.address.as_str(), location.port));
    tokio::pin!(connect);
    let stream = tokio::select! {
        result = connect.as_mut() => result,
        _ = tokio::time::sleep(timeout) => {
            return Err(ChainFailure::Hop {
                hop: Box::new(location.clone()),
                error: Box::new(ConnectError::TimedOut { target: location.target() }),
            });
        }
        _ = cancel.cancelled() => {
            return Err(ChainFailure::Cancelled { hop: Some(Box::new(location.clone())) });
        }
    };
    let stream = stream.map_err(|error| ChainFailure::Hop {
        hop: Box::new(location.clone()),
        error: Box::new(transport::io_connect_error(&location.target(), error)),
    })?;
    let _ = stream.set_nodelay(true);
    let (stream, bridge) = transport::bridge_tcp(stream, cancel.clone());
    Ok(OpenedIngress {
        stream,
        proxy: None,
        bridge: Some(bridge),
    })
}

fn take_recorded(recorded: &Mutex<Option<ConnectError>>) -> Option<ConnectError> {
    recorded.lock().ok().and_then(|mut slot| slot.take())
}

#[allow(clippy::too_many_arguments)]
async fn drive_shell(
    jumps: &mut [LiveHop],
    target: LiveHop,
    commands: &mut UnboundedReceiver<Command>,
    attempt: &Attempt,
    files: sftp::Wiring,
    transfers: transfer::Wiring,
    forward_events: tokio::sync::mpsc::UnboundedSender<forwarding::ForwardEvent>,
    gate: Arc<forwarding::ForwardGate>,
    x11_events: &mut UnboundedReceiver<X11Notice>,
    agent_forward_events: &mut UnboundedReceiver<AgentForwardStatus>,
) -> Result<(), ChainFailure> {
    let LiveHop {
        location,
        handle,
        proxy,
        bridge,
        lost,
        ..
    } = target;
    let handle = Arc::new(handle);
    let result = drive_shell_inner(
        jumps,
        location,
        &handle,
        lost,
        commands,
        attempt,
        files,
        transfers,
        forward_events,
        gate,
        x11_events,
        agent_forward_events,
    )
    .await;
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        handle.disconnect(Disconnect::ByApplication, "", ""),
    )
    .await;
    drop_ingress(proxy, bridge).await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn drive_shell_inner(
    jumps: &mut [LiveHop],
    location: HopLocation,
    handle: &Arc<client::Handle<HopHandler>>,
    mut carrier_lost: watch::Receiver<Option<String>>,
    commands: &mut UnboundedReceiver<Command>,
    attempt: &Attempt,
    files: sftp::Wiring,
    transfers: transfer::Wiring,
    forward_events: tokio::sync::mpsc::UnboundedSender<forwarding::ForwardEvent>,
    gate: Arc<forwarding::ForwardGate>,
    x11_events: &mut UnboundedReceiver<X11Notice>,
    agent_forward_events: &mut UnboundedReceiver<AgentForwardStatus>,
) -> Result<(), ChainFailure> {
    let events = &attempt.events;
    let cancel = &attempt.cancel;
    let size = attempt.size;
    let open_commands = attempt.open_commands.clone();
    let mut forwards =
        forwarding::ForwardLoop::new(forward_events, Arc::clone(&gate), open_commands.clone());
    let report_x11 = |status: X11Status| {
        let _ = events.send(ChainEvent::X11 {
            hop: location.clone(),
            status,
        });
    };
    let report_agent = |status: AgentForwardStatus| {
        let _ = events.send(ChainEvent::AgentForward {
            hop: location.clone(),
            status,
        });
    };

    let mut primary_channel_num: Option<u32> = None;
    let shell = if attempt.open_shell {
        // The local display is checked before the request is sent, so a machine with
        // no X server says so at once instead of leaving a remote program to fail on
        // its own. Either way the shell below is opened as it always was.
        if !attempt.x11.mode().is_enabled() {
            // A session that forwards nothing says so: the bar states the mode rather
            // than leaving the reader to guess whether a display was requested.
            report_x11(X11Status::Off);
        }
        let prepared = if attempt.x11.mode().is_enabled() {
            // A display that is not there, an authority file without a cookie and a
            // display that cannot issue a restricted cookie are reported before the
            // request is sent, and never stop the shell below.
            match x11::arm(attempt.x11.mode()).await {
                Ok(prepared) => Some(prepared),
                Err(failure) => {
                    report_x11(X11Status::Failed {
                        reason: failure.to_string(),
                        next_step: failure.next_step(),
                    });
                    None
                }
            }
        } else {
            None
        };
        let mut agent_ready_to_request = false;
        if !attempt.agent_forward.enabled() {
            report_agent(AgentForwardStatus::Off);
        } else {
            match agent::prepare_forward(attempt.agent_forward.kind()).await {
                Ok(()) => agent_ready_to_request = true,
                Err(error) => {
                    attempt.agent_forward.fail(
                        error.to_string(),
                        format!(
                            "{} The SSH session itself is not affected.",
                            error.next_step()
                        ),
                    );
                }
            }
        }
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|error| ChainFailure::Hop {
                hop: Box::new(location.clone()),
                error: Box::new(ConnectError::PtyRejected {
                    reason: error.to_string(),
                }),
            })?;
        let channel_num = channel.id().number();
        primary_channel_num = Some(channel_num);
        attempt.shell_requests.begin_shell(channel_num);
        attempt.x11.shell_requests(channel_num, prepared.is_some());
        let size = size.clamped();
        attempt.shell_requests.push(channel_num, ShellRequest::Pty);
        channel
            .request_pty(
                true,
                TERM_VALUE,
                size.cols,
                size.rows,
                u32::from(size.pixel_width),
                u32::from(size.pixel_height),
                &[] as &[(russh::Pty, u32)],
            )
            .await
            .map_err(|error| ChainFailure::Hop {
                hop: Box::new(location.clone()),
                error: Box::new(ConnectError::PtyRejected {
                    reason: error.to_string(),
                }),
            })?;
        // The request has to precede the shell: a server sets `DISPLAY` and writes the
        // authority file while it prepares the session's environment, which happens
        // before the shell starts.
        if let Some(prepared) = prepared {
            attempt.shell_requests.push(channel_num, ShellRequest::X11);
            let requested = channel
                .request_x11(
                    true,
                    false,
                    x11::AUTH_NAME,
                    prepared.request_cookie(),
                    prepared.screen(),
                )
                .await;
            match requested {
                Ok(()) => {
                    attempt.x11.announce(&prepared);
                }
                Err(error) => {
                    let failure = x11::X11Failure::Lost {
                        detail: error.to_string(),
                    };
                    report_x11(X11Status::Failed {
                        reason: failure.to_string(),
                        next_step: failure.next_step(),
                    });
                }
            }
        }
        if agent_ready_to_request && attempt.agent_forward.arm() {
            attempt
                .shell_requests
                .push(channel_num, ShellRequest::AgentForward);
            if let Err(error) = channel.agent_forward(true).await {
                attempt.agent_forward.fail(
                    error.to_string(),
                    "The SSH session itself is not affected.".to_owned(),
                );
            }
        }
        attempt
            .shell_requests
            .push(channel_num, ShellRequest::Shell);
        channel
            .request_shell(true)
            .await
            .map_err(|error| ChainFailure::Hop {
                hop: Box::new(location.clone()),
                error: Box::new(ConnectError::PtyRejected {
                    reason: error.to_string(),
                }),
            })?;
        Some(channel.split())
    } else {
        report_agent(AgentForwardStatus::Off);
        None
    };
    let has_other_holders = || {
        has_remaining_transport_holders(
            &attempt.transport_weak,
            &attempt.primary_released,
            &attempt.active_extra_shells,
        )
    };
    let mut shell = shell;
    if events
        .send(ChainEvent::Connected {
            hop: location.clone(),
        })
        .is_err()
    {
        if let Some((_, write_half)) = shell.take() {
            let _ = write_half.eof().await;
            let _ = write_half.close().await;
        }
        if let Some(num) = primary_channel_num.take() {
            attempt.shell_requests.finish_channel(num);
        }
        if !(carrier_lost.borrow().is_none() && has_other_holders()) {
            forwards.shutdown(handle).await;
            return Err(ChainFailure::Cancelled {
                hop: Some(Box::new(location)),
            });
        }
    }
    // Which system the target runs, asked on a channel of its own once its shell is
    // up, so the question never reaches the terminal.
    if attempt.probe_platform && shell.is_some() {
        let (open, events) = (open_commands.clone(), events.clone());
        tokio::spawn(async move {
            if let Some(platform) = crate::platform::probe(open).await {
                let _ = events.send(ChainEvent::Platform(platform.to_owned()));
            }
        });
    }
    tokio::spawn(sftp::serve(files, open_commands.clone()));
    tokio::spawn(transfer::serve(transfers, open_commands));

    if let Some((mut read_half, write_half)) = shell {
        let write_half = Arc::new(write_half);
        let (input, mut input_task) = crate::input::writer(write_half.clone());
        let mut exit_code: Option<u32> = None;
        let mut x11_open = true;
        let mut agent_open = true;
        loop {
            tokio::select! {
                biased;
                index = hop_ended(jumps) => {
                    attempt.alive.store(false, Ordering::SeqCst);
                    forwards.shutdown(handle).await;
                    return Err(hop_disconnected(&jumps[index]));
                }
                changed = carrier_lost.changed() => {
                    if changed.is_err() || carrier_lost.borrow().is_some() {
                        attempt.alive.store(false, Ordering::SeqCst);
                        // The target carrier also drops when a jump in front of
                        // it drops. Name that jump when it has reported, or
                        // reports before the wait ends.
                        let failure = blame_closed(jumps, &location, disconnect_detail(&carrier_lost)).await;
                        forwards.shutdown(handle).await;
                        return Err(failure);
                    }
                }
                _ = cancel.cancelled() => {
                    let _ = write_half.eof().await;
                    let _ = write_half.close().await;
                    if let Some(num) = primary_channel_num.take() {
                        attempt.shell_requests.finish_channel(num);
                    }
                    forwards.shutdown(handle).await;
                    let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                    return Ok(());
                }
                result = &mut input_task => {
                    let reason = match result { Ok(Err(reason)) => reason, _ => "the SSH input worker stopped".to_owned() };
                    let _ = write_half.eof().await;
                    let _ = write_half.close().await;
                    if let Some(num) = primary_channel_num.take() {
                        attempt.shell_requests.finish_channel(num);
                    }
                    if carrier_lost.borrow().is_none() && has_other_holders() {
                        let _ = events.send(ChainEvent::Failed(ChainFailure::Hop {
                            hop: Box::new(location.clone()),
                            error: Box::new(ConnectError::Disconnected { reason }),
                        }));
                        break;
                    }
                    attempt.alive.store(false, Ordering::SeqCst);
                    forwards.shutdown(handle).await;
                    return Err(ChainFailure::Hop { hop: Box::new(location.clone()), error: Box::new(ConnectError::Disconnected { reason }) });
                }
                status = agent_forward_events.recv(), if agent_open => {
                    match status {
                        Some(status) => {
                            if events
                                .send(ChainEvent::AgentForward {
                                    hop: location.clone(),
                                    status,
                                })
                                .is_err()
                            {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    attempt.shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(handle).await;
                                return Ok(());
                            }
                        }
                        None => agent_open = false,
                    }
                }
                notice = x11_events.recv(), if x11_open => {
                    match notice {
                        Some(X11Notice::Status(status)) => {
                            if events
                                .send(ChainEvent::X11 {
                                    hop: location.clone(),
                                    status,
                                })
                                .is_err()
                            {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    attempt.shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(handle).await;
                                return Ok(());
                            }
                        }
                        // A refusal is answered with what the target says about its own
                        // xauth, so the two server-side causes can be told apart.
                        Some(X11Notice::Refused) => {
                            let status = x11::refusal_status(handle).await;
                            if events
                                .send(ChainEvent::X11 {
                                    hop: location.clone(),
                                    status,
                                })
                                .is_err()
                            {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    attempt.shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(handle).await;
                                return Ok(());
                            }
                        }
                        None => x11_open = false,
                    }
                }
                command = commands.recv() => {
                    let Some(command) = command else {
                        let _ = write_half.eof().await;
                        let _ = write_half.close().await;
                        if let Some(num) = primary_channel_num.take() {
                            attempt.shell_requests.finish_channel(num);
                        }
                        forwards.shutdown(handle).await;
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(());
                    };
                    let Some(command) = forwards.accept_command(handle, command).await else {
                        continue;
                    };
                    match command {
                        Command::ClosePrimaryShell => {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                attempt.shell_requests.finish_channel(num);
                            }
                            if has_other_holders() {
                                break;
                            }
                            forwards.shutdown(handle).await;
                            let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                            return Ok(());
                        }
                        Command::Close => {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                attempt.shell_requests.finish_channel(num);
                            }
                            forwards.shutdown(handle).await;
                            let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                            return Ok(());
                        }
                        Command::OpenShell {
                            size,
                            term,
                            commands: shell_cmds,
                            events: shell_events,
                        } => {
                            spawn_additional_shell(
                                Arc::clone(handle),
                                Arc::clone(&attempt.shell_requests),
                                Arc::clone(&attempt.active_extra_shells),
                                gate.subscribe_lost(),
                                size,
                                term,
                                shell_cmds,
                                shell_events,
                            );
                        }
                        Command::Write(bytes) => {
                            if let Err(error) = input.send(bytes) {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    attempt.shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    let _ = events.send(ChainEvent::Failed(ChainFailure::Hop {
                                        hop: Box::new(location.clone()),
                                        error: Box::new(ConnectError::Disconnected {
                                            reason: error.to_string(),
                                        }),
                                    }));
                                    break;
                                }
                                forwards.shutdown(handle).await;
                                return Err(ChainFailure::Hop {
                                    hop: Box::new(location.clone()),
                                    error: Box::new(ConnectError::Disconnected { reason: error.to_string() }),
                                });
                            }
                        }
                        Command::Sftp(reply) => {
                            let _ = reply.send(open_sftp_channel(handle).await);
                        }
                        Command::Exec { command, reply } => {
                            let handle = Arc::clone(handle);
                            tokio::spawn(async move {
                                let result = open_exec_channel(&handle, &command).await;
                                if let Err(Ok(channel)) = reply.send(result) {
                                    let _ = channel.eof().await;
                                    let _ = channel.close().await;
                                }
                            });
                        }
                        Command::Resize(next) => {
                            if let Err(error) = write_half
                                .window_change(
                                    next.cols,
                                    next.rows,
                                    u32::from(next.pixel_width),
                                    u32::from(next.pixel_height),
                                )
                                .await
                            {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    attempt.shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    let _ = events.send(ChainEvent::Failed(ChainFailure::Hop {
                                        hop: Box::new(location.clone()),
                                        error: Box::new(ConnectError::Disconnected {
                                            reason: error.to_string(),
                                        }),
                                    }));
                                    break;
                                }
                                forwards.shutdown(handle).await;
                                return Err(ChainFailure::Hop {
                                    hop: Box::new(location.clone()),
                                    error: Box::new(ConnectError::Disconnected { reason: error.to_string() }),
                                });
                            }
                        }
                        Command::Forward(_) | Command::DirectTcp { .. } | Command::OpenStream { .. } => {}
                    }
                }
                message = read_half.wait() => match message {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if events.data(&data, ChainEvent::Data).await.is_err() {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                attempt.shell_requests.finish_channel(num);
                            }
                            if carrier_lost.borrow().is_none() && has_other_holders() {
                                break;
                            }
                            forwards.shutdown(handle).await;
                            return Ok(());
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => {
                        // A jump that died looks like the shell closing. Prefer the
                        // hop that actually dropped when it says so quickly.
                        if exit_code.is_none()
                            && let Some(index) = jump_died(jumps).await
                        {
                            forwards.shutdown(handle).await;
                            return Err(hop_disconnected(&jumps[index]));
                        }
                        let _ = events.send(ChainEvent::Exited { code: exit_code });
                        if let Some(num) = primary_channel_num.take() {
                            attempt.shell_requests.finish_channel(num);
                        }
                        if carrier_lost.borrow().is_none() && has_other_holders() {
                            break;
                        }
                        forwards.shutdown(handle).await;
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(());
                    }
                    Some(_) => {}
                },
            }
        }
    }

    let mut x11_open = true;
    loop {
        tokio::select! {
            biased;
            index = hop_ended(jumps) => {
                attempt.alive.store(false, Ordering::SeqCst);
                forwards.shutdown(handle).await;
                return Err(hop_disconnected(&jumps[index]));
            }
            changed = carrier_lost.changed() => {
                if changed.is_err() || carrier_lost.borrow().is_some() {
                    attempt.alive.store(false, Ordering::SeqCst);
                    let failure = blame_closed(jumps, &location, disconnect_detail(&carrier_lost)).await;
                    forwards.shutdown(handle).await;
                    return Err(failure);
                }
            }
            _ = cancel.cancelled() => {
                forwards.shutdown(handle).await;
                let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                return Ok(());
            }
            notice = x11_events.recv(), if x11_open => {
                match notice {
                    Some(X11Notice::Status(status)) => {
                        let _ = events.send(ChainEvent::X11 {
                            hop: location.clone(),
                            status,
                        });
                    }
                    // A refusal is answered with what the target says about its own
                    // xauth, so the two server-side causes can be told apart.
                    Some(X11Notice::Refused) => {
                        let status = x11::refusal_status(handle).await;
                        let _ = events.send(ChainEvent::X11 {
                            hop: location.clone(),
                            status,
                        });
                    }
                    None => x11_open = false,
                }
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    forwards.shutdown(handle).await;
                    let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                    return Ok(());
                };
                let Some(command) = forwards.accept_command(handle, command).await else {
                    continue;
                };
                match command {
                    Command::Close => {
                        forwards.shutdown(handle).await;
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(());
                    }
                    Command::OpenShell {
                        size,
                        term,
                        commands: shell_cmds,
                        events: shell_events,
                    } => {
                        spawn_additional_shell(
                            Arc::clone(handle),
                            Arc::clone(&attempt.shell_requests),
                            Arc::clone(&attempt.active_extra_shells),
                            gate.subscribe_lost(),
                            size,
                            term,
                            shell_cmds,
                            shell_events,
                        );
                    }
                    Command::Sftp(reply) => {
                        let _ = reply.send(open_sftp_channel(handle).await);
                    }
                    Command::Exec { command, reply } => {
                        let handle = Arc::clone(handle);
                        tokio::spawn(async move {
                            let result = open_exec_channel(&handle, &command).await;
                            if let Err(Ok(channel)) = reply.send(result) {
                                let _ = channel.eof().await;
                                let _ = channel.close().await;
                            }
                        });
                    }
                    Command::ClosePrimaryShell
                    | Command::Write(_)
                    | Command::Resize(_)
                    | Command::Forward(_)
                    | Command::DirectTcp { .. }
                    | Command::OpenStream { .. } => {}
                }
            }
        }
    }
}

fn hop_ended(hops: &mut [LiveHop]) -> impl Future<Output = usize> + '_ {
    std::future::poll_fn(move |cx| poll_dead_hop(hops, cx))
}

fn poll_dead_hop(hops: &mut [LiveHop], cx: &mut Context<'_>) -> Poll<usize> {
    for (index, hop) in hops.iter_mut().enumerate() {
        if hop.ended || hop.lost.borrow().is_some() || Pin::new(&mut hop.handle).poll(cx).is_ready()
        {
            hop.ended = true;
            return Poll::Ready(index);
        }
    }
    Poll::Pending
}

fn hop_disconnected(hop: &LiveHop) -> ChainFailure {
    ChainFailure::Hop {
        hop: Box::new(hop.location.clone()),
        error: Box::new(ConnectError::Disconnected {
            reason: disconnect_detail(&hop.lost),
        }),
    }
}

/// Names an earlier hop when the target's carrier died because that hop did.
async fn blame_closed(jumps: &mut [LiveHop], target: &HopLocation, reason: String) -> ChainFailure {
    match jump_died(jumps).await {
        Some(index) => hop_disconnected(&jumps[index]),
        None => ChainFailure::Hop {
            hop: Box::new(target.clone()),
            error: Box::new(ConnectError::Disconnected { reason }),
        },
    }
}

fn lost_hop(hops: &mut [LiveHop]) -> Option<usize> {
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    match poll_dead_hop(hops, &mut context) {
        Poll::Ready(index) => Some(index),
        Poll::Pending => None,
    }
}

async fn jump_died(hops: &mut [LiveHop]) -> Option<usize> {
    if hops.is_empty() {
        return None;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        if let Some(index) = lost_hop(hops) {
            return Some(index);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn cleanup(live: &mut Vec<LiveHop>) {
    while let Some(hop) = live.pop() {
        release_hop(hop).await;
    }
}

async fn release_hop(mut hop: LiveHop) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        hop.handle.disconnect(Disconnect::ByApplication, "", ""),
    )
    .await;
    if let Some(bridge) = hop.bridge.take() {
        bridge.abort();
    }
    if let Some(proxy) = hop.proxy.take() {
        proxy.shutdown().await;
    }
}

#[cfg(test)]
#[path = "chain_proxy_tests.rs"]
mod proxy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::client_config;

    #[test]
    fn every_hop_is_dialled_with_the_policy_the_chain_was_given() {
        let bastion = host("bastion", "10.0.0.1", 22);
        let mut web = host("web", "10.0.0.2", 22);
        web.set_jumps([bastion.id()]);
        let own = shellune_core::HostConnection::new(Some(50), Some(4), Some(11)).expect("valid");
        let policy = shellune_core::ConnectionDefaults::default().policy_for(Some(own));
        let request = ChainRequest::new(
            vec![bastion.clone(), web.clone()],
            web.id(),
            vec![password(bastion.id()), password(web.id())],
            PtySize::default(),
        )
        .with_connection_policy(policy);
        assert_eq!(request.policy, policy);

        // The configuration a hop is opened with comes from that policy, through the
        // same function a direct session uses: one mapping, so the two cannot drift.
        let config = client_config(&request.policy);
        assert_eq!(config.keepalive_interval, Some(Duration::from_secs(50)));
        assert_eq!(config.keepalive_max, 4);
        assert_eq!(config.inactivity_timeout, None);
        assert_eq!(request.policy.connect_timeout(), Duration::from_secs(11));

        let deadline_only = request.with_connect_timeout(Duration::from_secs(2));
        assert_eq!(
            deadline_only.policy.connect_timeout(),
            Duration::from_secs(2)
        );
        assert_eq!(
            client_config(&deadline_only.policy).keepalive_interval,
            Some(Duration::from_secs(50)),
            "a shorter deadline does not silently change the keepalive"
        );
    }

    fn host(name: &str, address: &str, port: u16) -> HostConfig {
        HostConfig::new(name, address, port, "deploy").expect("valid host")
    }

    fn password(host_id: HostId) -> HopAuth {
        HopAuth::new(
            host_id,
            AuthMethod::password("hunter2"),
            KnownHostKey::Unknown,
        )
    }

    #[test]
    fn the_chain_is_the_jumps_in_order_then_the_target() {
        let gateway = host("gateway", "10.0.0.1", 22);
        let mut bastion = host("bastion", "10.0.0.2", 22);
        bastion.set_jumps([gateway.id()]);
        let mut web = host("web", "10.0.0.3", 2222);
        web.set_jumps([bastion.id()]);
        let planned = plan_chain(
            &[gateway.clone(), bastion.clone(), web.clone()],
            web.id(),
            vec![
                password(gateway.id()),
                password(bastion.id()),
                password(web.id()),
            ],
            SshSecurityProfile::Modern,
        )
        .expect("the chain resolves");
        let names: Vec<&str> = planned
            .iter()
            .map(|hop| hop.location.name.as_str())
            .collect();
        assert_eq!(names, ["gateway", "bastion", "web"]);
        assert_eq!(planned[2].location.port, 2222);
        assert_eq!(planned[2].location.address, "10.0.0.3");
        assert!(planned.iter().all(|hop| hop.proxy_template.is_none()));
    }

    #[test]
    fn a_repeated_jump_is_dialled_once() {
        let bastion = host("bastion", "10.0.0.2", 22);
        let mut web = host("web", "10.0.0.3", 22);
        web.set_jumps([bastion.id(), bastion.id()]);
        let planned = plan_chain(
            &[bastion.clone(), web.clone()],
            web.id(),
            vec![password(bastion.id()), password(web.id())],
            SshSecurityProfile::Modern,
        )
        .expect("duplicates collapse");
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].location.host_id, bastion.id());
        assert_eq!(planned[1].location.host_id, web.id());
    }

    #[test]
    fn a_cycle_or_a_missing_hop_is_refused_before_any_credentials_are_required() {
        let mut gateway = host("gateway", "10.0.0.1", 22);
        let mut bastion = host("bastion", "10.0.0.2", 22);
        gateway.set_jumps([bastion.id()]);
        bastion.set_jumps([gateway.id()]);
        let error = plan_chain(
            &[gateway.clone(), bastion.clone()],
            gateway.id(),
            Vec::new(),
            SshSecurityProfile::Modern,
        )
        .expect_err("a loop is not a chain");
        let ChainFailure::NotDialed { message, .. } = error else {
            panic!("expected a pre-dial refusal, got {error:?}");
        };
        assert!(message.contains("loops"), "{message}");
        assert!(message.contains("Nothing was connected"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");

        let missing = HostId::new();
        let mut web = host("web", "10.0.0.3", 22);
        web.set_jumps([missing]);
        let error = plan_chain(
            &[web.clone()],
            web.id(),
            Vec::new(),
            SshSecurityProfile::Modern,
        )
        .expect_err("missing hop");
        let ChainFailure::NotDialed { message, .. } = error else {
            panic!("expected a pre-dial refusal, got {error:?}");
        };
        assert!(message.contains("not saved"), "{message}");
        assert!(message.contains(&missing.to_string()), "{message}");
    }

    #[test]
    fn a_host_with_both_a_jump_and_a_proxy_command_is_not_dialled() {
        let bastion = host("bastion", "10.0.0.2", 22);
        let mut web = host("web", "10.0.0.3", 22);
        web.set_jumps([bastion.id()]);
        web.set_proxy_command(Some("nc %h %p"))
            .expect("no proxy is set");
        let error = plan_chain(
            &[bastion.clone(), web.clone()],
            web.id(),
            vec![password(bastion.id()), password(web.id())],
            SshSecurityProfile::Modern,
        )
        .expect_err("both ways is not a chain");
        let message = error.to_string();
        assert!(message.contains("ProxyCommand"), "{message}");
        assert!(message.contains("no command was run"), "{message}");
        assert!(!message.contains("hunter2"), "{message}");
    }

    #[test]
    fn a_hop_without_credentials_is_named_and_not_dialled() {
        let bastion = host("bastion", "10.0.0.2", 22);
        let mut web = host("web", "10.0.0.3", 22);
        web.set_jumps([bastion.id()]);
        let error = plan_chain(
            &[bastion.clone(), web.clone()],
            web.id(),
            vec![password(web.id())],
            SshSecurityProfile::Modern,
        )
        .expect_err("bastion has no credentials");
        let message = error.to_string();
        assert!(message.contains("bastion"), "{message}");
        assert!(message.contains("needs credentials"), "{message}");
        assert!(message.contains("Nothing was connected"), "{message}");
    }

    #[test]
    fn a_trust_answer_reaches_only_the_hop_that_is_asking() {
        let slot = AnswerSlot::new();
        let asking = HostId::new();
        let other = HostId::new();
        assert!(
            !slot.answer(asking, true),
            "nothing is asking yet, so the answer is not used"
        );
        let (sender, mut receiver) = oneshot::channel();
        slot.install(asking, sender);
        assert!(
            !slot.answer(other, true),
            "a different hop must not accept this question"
        );
        assert!(slot.answer(asking, true));
        assert_eq!(receiver.try_recv().ok(), Some(true));
        let (sender, mut receiver) = oneshot::channel();
        slot.install(asking, sender);
        slot.close();
        assert!(
            !slot.answer(asking, true),
            "a closed hop does not accept a late answer"
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn chain_session_keeps_pixel_dimensions_and_resizes_on_pixel_only_changes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
        let port = listener.local_addr().expect("addr").port();
        let target = host("target", "127.0.0.1", port);
        let initial = PtySize::new(90, 28).with_pixels(810, 504);
        let request = ChainRequest::new(
            vec![target.clone()],
            target.id(),
            vec![password(target.id())],
            initial,
        );
        let mut session = ChainSession::connect(request);
        assert_eq!(session.size(), initial);
        let pixel_only = PtySize::new(90, 28).with_pixels(900, 560);
        session
            .resize(pixel_only)
            .expect("pixel-only resize queues while dialing");
        assert_eq!(session.size(), pixel_only);
        session.close();
    }

    #[test]
    fn chain_server_receives_initial_and_pixel_only_pty_pixel_dimensions() {
        use russh::server;

        struct SizePeer {
            tx: std::sync::mpsc::Sender<(&'static str, u32, u32, u32, u32)>,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for SizePeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> Result<server::Auth, Self::Error> {
                Ok(server::Auth::Accept)
            }

            async fn channel_open_session(
                &mut self,
                channel: russh::Channel<server::Msg>,
                reply: server::ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
                self.channels.push(channel);
                Ok(())
            }

            async fn pty_request(
                &mut self,
                channel: russh::ChannelId,
                _: &str,
                col_width: u32,
                row_height: u32,
                pix_width: u32,
                pix_height: u32,
                _: &[(russh::Pty, u32)],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                let _ = self
                    .tx
                    .send(("pty", col_width, row_height, pix_width, pix_height));
                session.channel_success(channel)
            }

            async fn window_change_request(
                &mut self,
                _: russh::ChannelId,
                col_width: u32,
                row_height: u32,
                pix_width: u32,
                pix_height: u32,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                let _ = self
                    .tx
                    .send(("resize", col_width, row_height, pix_width, pix_height));
                Ok(())
            }

            async fn shell_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[23; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![key],
            inactivity_timeout: Some(Duration::from_secs(5)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        let server_task = runtime.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let running = server::run_stream(
                config,
                socket,
                SizePeer {
                    tx,
                    channels: Vec::new(),
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });

        let target = host("target", "127.0.0.1", port);
        let initial = PtySize::new(92, 26).with_pixels(828, 468);
        let request = ChainRequest::new(
            vec![target.clone()],
            target.id(),
            vec![HopAuth::new(
                target.id(),
                AuthMethod::password("secret"),
                known,
            )],
            initial,
        );
        let mut session = ChainSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if session
                .drain()
                .iter()
                .any(|event| matches!(event, ChainEvent::Connected { .. }))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "chain SSH session did not connect"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("pty", 92, 26, 828, 468)
        );

        let full_resize = PtySize::new(112, 34).with_pixels(1008, 612);
        session.resize(full_resize).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("resize", 112, 34, 1008, 612)
        );

        let pixel_only = PtySize::new(112, 34).with_pixels(1120, 680);
        session.resize(pixel_only).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("resize", 112, 34, 1120, 680)
        );

        session.close();
        let _ = runtime.block_on(server_task);
    }

    #[test]
    fn chain_keyboard_interactive_challenge_targets_only_asking_hop() {
        use russh::server;

        struct KbdOnlyPeer {
            asked: bool,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for KbdOnlyPeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> Result<server::Auth, Self::Error> {
                let mut methods = russh::MethodSet::empty();
                methods.push(russh::MethodKind::KeyboardInteractive);
                Ok(server::Auth::Reject {
                    proceed_with_methods: Some(methods),
                    partial_success: false,
                })
            }

            async fn auth_keyboard_interactive<'a>(
                &'a mut self,
                _: &str,
                _: &str,
                response: Option<server::Response<'a>>,
            ) -> Result<server::Auth, Self::Error> {
                if !self.asked {
                    self.asked = true;
                    return Ok(server::Auth::Partial {
                        name: std::borrow::Cow::Borrowed("Chain MFA"),
                        instructions: std::borrow::Cow::Borrowed("Enter token."),
                        prompts: std::borrow::Cow::Owned(vec![(
                            std::borrow::Cow::Borrowed("Token: "),
                            false,
                        )]),
                    });
                }
                let answers: Vec<String> = response
                    .map(|r| {
                        r.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                            .collect()
                    })
                    .unwrap_or_default();
                if answers == ["998877"] {
                    Ok(server::Auth::Accept)
                } else {
                    Ok(server::Auth::reject())
                }
            }

            async fn channel_open_session(
                &mut self,
                channel: russh::Channel<server::Msg>,
                reply: server::ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
                self.channels.push(channel);
                Ok(())
            }

            async fn pty_request(
                &mut self,
                channel: russh::ChannelId,
                _: &str,
                _: u32,
                _: u32,
                _: u32,
                _: u32,
                _: &[(russh::Pty, u32)],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)
            }

            async fn shell_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[47; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![key],
            inactivity_timeout: Some(Duration::from_secs(10)),
            auth_rejection_time: Duration::from_millis(20),
            auth_rejection_time_initial: Some(Duration::from_millis(20)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = runtime.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let running = server::run_stream(
                config,
                socket,
                KbdOnlyPeer {
                    asked: false,
                    channels: Vec::new(),
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });

        let target = host("target", "127.0.0.1", port);
        let request = ChainRequest::new(
            vec![target.clone()],
            target.id(),
            vec![HopAuth::new(
                target.id(),
                AuthMethod::password("ignored-by-kbd-only-server"),
                known,
            )],
            PtySize::default(),
        );
        let mut session = ChainSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let asked_hop = loop {
            let mut found = None;
            for event in session.drain() {
                match event {
                    ChainEvent::AuthChallenge { hop, challenge } => {
                        assert_eq!(challenge.prompts.len(), 1);
                        assert!(!challenge.prompts[0].echo);
                        found = Some(hop.host_id);
                    }
                    ChainEvent::Failed(failure) => panic!("unexpected chain failure: {failure}"),
                    _ => {}
                }
            }
            if let Some(hop_id) = found {
                break hop_id;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(asked_hop, target.id());
        // Answering with a different HostId must be rejected and leave the question open.
        assert!(!session.answer_auth_challenge(HostId::new(), Some(vec![SecretString::new("0")])));
        assert!(
            session.answer_auth_challenge(target.id(), Some(vec![SecretString::new("998877")]))
        );

        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    ChainEvent::Connected { .. } => connected = true,
                    ChainEvent::Failed(failure) => panic!("chain failed after answer: {failure}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }

        session.close();
        server_task.abort();
    }

    #[cfg(unix)]
    #[test]
    fn chain_agent_forwarding_bridges_target_only_and_rejects_intermediate_jump_hop() {
        use russh::keys::agent::client::AgentClient;
        use russh::server;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BastionPeer {
            saw_agent_req: Arc<AtomicBool>,
            unsolicited_result: std::sync::mpsc::Sender<Result<(), String>>,
        }

        impl server::Handler for BastionPeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> Result<server::Auth, Self::Error> {
                Ok(server::Auth::Accept)
            }

            async fn agent_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<bool, Self::Error> {
                self.saw_agent_req.store(true, Ordering::SeqCst);
                session.channel_success(channel)?;
                Ok(true)
            }

            async fn channel_open_direct_tcpip(
                &mut self,
                channel: russh::Channel<server::Msg>,
                host_to_connect: &str,
                port_to_connect: u32,
                _originator_address: &str,
                _originator_port: u32,
                reply: server::ChannelOpenHandle,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                let Ok(mut upstream) =
                    tokio::net::TcpStream::connect((host_to_connect, port_to_connect as u16)).await
                else {
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    return Ok(());
                };
                reply.accept().await;
                let mut stream = channel.into_stream();
                tokio::spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
                });

                // Simulate a compromised intermediate bastion attempting an unsolicited
                // agent-forward channel open while proxying to the target.
                let handle = session.handle();
                let tx = self.unsolicited_result.clone();
                tokio::spawn(async move {
                    match handle.channel_open_agent().await {
                        Ok(_) => {
                            let _ = tx.send(Ok(()));
                        }
                        Err(error) => {
                            let _ = tx.send(Err(format!("{error:?}")));
                        }
                    }
                });
                Ok(())
            }
        }

        struct TargetPeer {
            saw_agent_req: Arc<AtomicBool>,
            agent_identities: std::sync::mpsc::Sender<Result<Vec<String>, String>>,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for TargetPeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> Result<server::Auth, Self::Error> {
                Ok(server::Auth::Accept)
            }

            async fn channel_open_session(
                &mut self,
                channel: russh::Channel<server::Msg>,
                reply: server::ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
                self.channels.push(channel);
                Ok(())
            }

            async fn pty_request(
                &mut self,
                channel: russh::ChannelId,
                _: &str,
                _: u32,
                _: u32,
                _: u32,
                _: u32,
                _: &[(russh::Pty, u32)],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)
            }

            async fn agent_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<bool, Self::Error> {
                self.saw_agent_req.store(true, Ordering::SeqCst);
                session.channel_success(channel)?;
                Ok(true)
            }

            async fn shell_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)?;
                let handle = session.handle();
                let tx = self.agent_identities.clone();
                tokio::spawn(async move {
                    match handle.channel_open_agent().await {
                        Ok(agent_channel) => {
                            let mut client = AgentClient::connect(agent_channel.into_stream());
                            match client.request_identities().await {
                                Ok(ids) => {
                                    let fps = ids
                                        .into_iter()
                                        .map(|id| {
                                            id.public_key()
                                                .fingerprint(ssh_key::HashAlg::Sha256)
                                                .to_string()
                                        })
                                        .collect();
                                    let _ = tx.send(Ok(fps));
                                }
                                Err(error) => {
                                    let _ = tx.send(Err(error.to_string()));
                                }
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(Err(format!("{error:?}")));
                        }
                    }
                });
                Ok(())
            }
        }

        let _env_lock = crate::agent::test_agent::env_lock();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let agent_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[51; 32]));
        let expected_fp = agent_key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        let mock_agent =
            crate::agent::test_agent::IdentityMockAgent::start(&runtime, agent_key.public_key());
        let _sock = crate::agent::test_agent::EnvSockGuard::set(mock_agent.path());

        let bastion_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[53; 32]));
        let bastion_known = KnownHostKey::Trusted {
            fingerprint: bastion_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let target_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[55; 32]));
        let target_known = KnownHostKey::Trusted {
            fingerprint: target_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };

        let bastion_listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let bastion_port = bastion_listener.local_addr().unwrap().port();
        let bastion_saw_req = Arc::new(AtomicBool::new(false));
        let bastion_saw_req_clone = Arc::clone(&bastion_saw_req);
        let (bastion_tx, bastion_rx) = std::sync::mpsc::channel();
        let bastion_cfg = Arc::new(server::Config {
            keys: vec![bastion_key],
            inactivity_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let bastion_task = runtime.spawn(async move {
            let (socket, _) = bastion_listener.accept().await.unwrap();
            let running = server::run_stream(
                bastion_cfg,
                socket,
                BastionPeer {
                    saw_agent_req: bastion_saw_req_clone,
                    unsolicited_result: bastion_tx,
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });

        let target_listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_saw_req = Arc::new(AtomicBool::new(false));
        let target_saw_req_clone = Arc::clone(&target_saw_req);
        let (target_tx, target_rx) = std::sync::mpsc::channel();
        let target_cfg = Arc::new(server::Config {
            keys: vec![target_key],
            inactivity_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let target_task = runtime.spawn(async move {
            let (socket, _) = target_listener.accept().await.unwrap();
            let running = server::run_stream(
                target_cfg,
                socket,
                TargetPeer {
                    saw_agent_req: target_saw_req_clone,
                    agent_identities: target_tx,
                    channels: Vec::new(),
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });

        let bastion = host("bastion", "127.0.0.1", bastion_port);
        let mut target = host("target", "127.0.0.1", target_port);
        target.set_jumps([bastion.id()]);
        target.set_forward_agent(true);

        let request = ChainRequest::new(
            vec![bastion.clone(), target.clone()],
            target.id(),
            vec![
                HopAuth::new(bastion.id(), AuthMethod::password("p1"), bastion_known),
                HopAuth::new(target.id(), AuthMethod::password("p2"), target_known),
            ],
            PtySize::default(),
        )
        .with_forward_agent(true);

        let mut session = ChainSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut saw_connected = false;
        let mut saw_ready = false;
        while !(saw_connected && saw_ready) {
            for event in session.drain() {
                match event {
                    ChainEvent::Connected { .. } => saw_connected = true,
                    ChainEvent::AgentForward {
                        hop,
                        status: AgentForwardStatus::Ready { .. },
                    } => {
                        assert_eq!(hop.host_id, target.id());
                        saw_ready = true;
                    }
                    ChainEvent::Failed(failure) => panic!("unexpected failure: {failure}"),
                    _ => {}
                }
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }

        // Bastion MUST NOT receive agent_request and its unsolicited open MUST be rejected!
        assert!(
            !bastion_saw_req.load(Ordering::SeqCst),
            "intermediate jump hop must never receive auth-agent-req@openssh.com"
        );
        let bastion_err = bastion_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect_err("intermediate jump hop must be rejected when opening agent channel");
        assert!(
            bastion_err.contains("AdministrativelyProhibited"),
            "expected AdministrativelyProhibited on bastion, got {bastion_err}"
        );

        // Target MUST receive agent_request and read the local agent identity!
        assert!(target_saw_req.load(Ordering::SeqCst));
        let ids = target_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .expect("target hop must read forwarded local agent");
        assert_eq!(ids, vec![expected_fp]);

        session.close();
        bastion_task.abort();
        target_task.abort();
    }
}
