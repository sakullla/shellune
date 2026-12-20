//! One remote session: host trust, one authentication method and a real remote PTY.
//!
//! The shape of this module follows the local PTY in shellune-terminal on purpose:
//! a background thread owns the async runtime, the shell polls for events and sends
//! commands, and nothing in the window ever awaits the network. That is what lets
//! the same terminal pane drive a remote shell without knowing that SSH exists.
//!
//! Four rules hold:
//!
//! * an unknown identity is only used after the user answers the question, so
//!   check_server_key blocks on a decision instead of guessing;
//! * the connect deadline belongs to the machine, not to the user: it covers TCP and
//!   the key exchange up to the question about the identity, and stops there, so
//!   comparing a fingerprint for a minute is never reported as a timeout;
//! * a changed identity ends the attempt and is never turned into an "accept the new
//!   key" flow, because the trust record must not be overwritten by a connection
//!   that was not deliberately re-authorised;
//! * exactly one authentication method is tried. A failure is reported as that
//!   method failing, and the user chooses another one, which is why nothing here
//!   loops over methods behind the user's back.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::Duration;

use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg};
use russh::{Channel, ChannelMsg, Disconnect, MethodKind, MethodSet};
use shellune_core::{
    AgentKind, AuthMethod, ConnectionPolicy, DEFAULT_CONNECT_TIMEOUT_SECS,
    DEFAULT_KEEPALIVE_INTERVAL_SECS, HostId, SecretString, SshSecurityProfile, X11Forwarding,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};

use crate::agent::{self, AgentForwardGate, AgentForwardStatus};
use crate::auth::load_private_key;
use crate::error::ConnectError;
use crate::forwarding::{self, ForwardLink};
use crate::hostkey::{HostKeyPrompt, HostKeyVerdict, KnownHostKey, KnownHostKeys, PresentedKey};
use crate::keys::{self, ManagedKeyError};
use crate::pqc::{self, CompositeSigner};
use crate::security::{self, NegotiatedSecurity};
use crate::sftp::{self, ChannelFailure, FileLink};
use crate::transfer::{self, TransferLink};
use crate::x11::{self, X11Gate, X11Notice, X11Status};

/// Value of the TERM variable the remote shell is told about.
///
/// The same value the local PTY uses, so a program that looks right locally looks
/// the same over SSH.
pub const TERM_VALUE: &str = "xterm-256color";

/// Default timeout for a single `keyboard-interactive` authentication prompt.
pub const AUTH_CHALLENGE_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum number of consecutive `keyboard-interactive` InfoRequest rounds per attempt.
const MAX_CHALLENGE_ROUNDS: usize = 32;

/// One prompt inside an SSH `keyboard-interactive` authentication challenge (RFC 4256).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthChallengePrompt {
    /// Server-supplied prompt text.
    pub prompt: String,
    /// Whether the user's input may be echoed (`true`) or must be masked (`false`).
    pub echo: bool,
}

/// An SSH `keyboard-interactive` authentication challenge presented by the server (R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthChallenge {
    /// Optional title/name sent by the server.
    pub name: String,
    /// Optional instructions sent by the server.
    pub instructions: String,
    /// Prompts the user must answer, in order.
    pub prompts: Vec<AuthChallengePrompt>,
}

/// Strips control sequences (keeping newlines and tabs) and bounds server-supplied prompt text.
fn sanitize_challenge_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(max_chars)
        .collect()
}

/// Thread-safe slot holding one pending `keyboard-interactive` answer oneshot.
pub(crate) struct ChallengeSlot {
    current: Mutex<Option<PendingChallenge>>,
}

struct PendingChallenge {
    host_id: Option<HostId>,
    reply: oneshot::Sender<Option<Vec<SecretString>>>,
}

impl ChallengeSlot {
    pub(crate) fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    pub(crate) fn install(
        &self,
        host_id: Option<HostId>,
    ) -> oneshot::Receiver<Option<Vec<SecretString>>> {
        let (sender, receiver) = oneshot::channel();
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = Some(PendingChallenge {
            host_id,
            reply: sender,
        });
        receiver
    }

    pub(crate) fn answer(
        &self,
        host_id: Option<HostId>,
        responses: Option<Vec<SecretString>>,
    ) -> bool {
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
        let pending = slot.take().expect("pending challenge was just checked");
        pending.reply.send(responses).is_ok()
    }

    pub(crate) fn clear_if(&self, host_id: Option<HostId>) {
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

    pub(crate) fn close(&self) {
        let mut slot = self
            .current
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = None;
    }
}

/// Wiring that lets [`authenticate`] ask the caller to answer a `keyboard-interactive` challenge.
pub(crate) struct ChallengeContext {
    pub slot: Arc<ChallengeSlot>,
    pub host_id: Option<HostId>,
    pub emit: Box<dyn Fn(AuthChallenge) -> bool + Send + Sync>,
    pub cancel: crate::transport::Cancel,
    pub timeout: Duration,
}

/// Ordered channel requests sent on the shell channel with `want_reply = true`.
///
/// The SSH protocol delivers `channel_success` and `channel_failure` in strict FIFO
/// order per channel, so this queue routes each reply to either X11 or Agent forwarding
/// without cross-talk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellRequest {
    Pty,
    X11,
    AgentForward,
    Shell,
}

struct ShellRequestQueueInner {
    channels: HashMap<u32, VecDeque<ShellRequest>>,
}

pub(crate) struct ShellRequestQueue {
    inner: Mutex<ShellRequestQueueInner>,
}

impl ShellRequestQueue {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ShellRequestQueueInner {
                channels: HashMap::new(),
            }),
        })
    }

    pub(crate) fn begin_shell(&self, channel: u32) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.channels.insert(channel, VecDeque::new());
        }
    }

    pub(crate) fn push(&self, channel: u32, request: ShellRequest) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .channels
                .entry(channel)
                .or_default()
                .push_back(request);
        }
    }

    pub(crate) fn pop_for(&self, channel: u32) -> Option<ShellRequest> {
        let mut inner = self.inner.lock().ok()?;
        let queue = inner.channels.get_mut(&channel)?;
        queue.pop_front()
    }

    pub(crate) fn finish_channel(&self, channel: u32) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.channels.remove(&channel);
        }
    }
}

/// Commands routed to a single multiplexed shell channel opened via
/// [`SharedSshTransport::open_additional_shell`].
pub(crate) enum ShellCommand {
    Write(shellune_core::io_budget::InputChunk),
    Resize(PtySize),
    Close,
}

/// Shared lifetime and multiplexing state behind [`SharedSshTransport`].
pub(crate) struct SharedTransportInner {
    commands: UnboundedSender<Command>,
    stop: crate::transport::Cancel,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    target: String,
    close_ack_timeout: Duration,
    close_label: &'static str,
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
    next_shell_id: AtomicU64,
    active_extra_shells: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    primary_released: Arc<AtomicBool>,
    shutdown_started: AtomicBool,
}

impl SharedTransportInner {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        commands: UnboundedSender<Command>,
        stop: crate::transport::Cancel,
        worker: Option<thread::JoinHandle<()>>,
        target: String,
        close_ack_timeout: Duration,
        close_label: &'static str,
        negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
        active_extra_shells: Arc<AtomicUsize>,
        alive: Arc<AtomicBool>,
        primary_released: Arc<AtomicBool>,
    ) -> Self {
        Self {
            commands,
            stop,
            worker: Mutex::new(worker),
            target,
            close_ack_timeout,
            close_label,
            negotiated,
            next_shell_id: AtomicU64::new(1),
            active_extra_shells,
            alive,
            primary_released,
            shutdown_started: AtomicBool::new(false),
        }
    }

    pub(crate) fn shutdown(&self) -> Vec<String> {
        if self.shutdown_started.swap(true, Ordering::SeqCst) {
            return Vec::new();
        }
        self.alive.store(false, Ordering::SeqCst);
        self.stop.fire();
        let _ = self.commands.send(Command::Close);
        let mut notes = Vec::new();
        let worker = self.worker.lock().ok().and_then(|mut slot| slot.take());
        if let Some(worker) = worker {
            let deadline = std::time::Instant::now() + self.close_ack_timeout;
            loop {
                if worker.is_finished() {
                    if worker.join().is_err() {
                        notes.push(format!(
                            "the {} to {} ended in a panic while it closed",
                            self.close_label, self.target
                        ));
                    }
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    notes.push(format!(
                        "the {} to {} did not confirm its close within {} ms; the session is disconnected locally but the worker may still be finishing",
                        self.close_label,
                        self.target,
                        self.close_ack_timeout.as_millis()
                    ));
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
        notes
    }
}

impl Drop for SharedTransportInner {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Reference-counted handle to an authenticated SSH transport (R10).
///
/// Cloning this handle or opening additional shells via [`Self::open_additional_shell`]
/// keeps the underlying SSH connection, jump chain, SFTP, transfers, and port forwards
/// alive even if the primary shell pane or any sibling shell pane closes. The transport
/// disconnects only when the final holder drops or when the remote connection ends.
#[derive(Clone)]
pub struct SharedSshTransport {
    inner: Arc<SharedTransportInner>,
}

impl SharedSshTransport {
    pub(crate) fn new(inner: Arc<SharedTransportInner>) -> Self {
        Self { inner }
    }

    pub(crate) fn downgrade(&self) -> Weak<SharedTransportInner> {
        Arc::downgrade(&self.inner)
    }

    /// Marks the primary session holder as released before `self.transport.take()`.
    pub(crate) fn mark_primary_released(&self) {
        self.inner.primary_released.store(true, Ordering::SeqCst);
    }

    /// Fires the stop signal before releasing resources when `self` is the final strong
    /// reference; does nothing while sibling shells still share this transport.
    pub(crate) fn fire_stop_if_unique(&self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.inner.stop.fire();
        }
    }

    /// Shuts down the underlying transport immediately if `self` is the final strong
    /// reference; otherwise leaves sibling shells, SFTP, and forwards running untouched.
    pub(crate) fn release(self) -> Vec<String> {
        match Arc::try_unwrap(self.inner) {
            Ok(inner) => inner.shutdown(),
            Err(shared) => {
                drop(shared);
                Vec::new()
            }
        }
    }

    /// Target address (`user@host:port`) of this SSH transport.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.inner.target
    }

    /// Whether the underlying transport is still open and accepting new channels.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::SeqCst) && !self.inner.commands.is_closed()
    }

    /// Per-hop negotiated security telemetry captured from `Handler::kex_done` (R2).
    #[must_use]
    pub fn negotiated_security(&self) -> Vec<NegotiatedSecurity> {
        self.inner
            .negotiated
            .lock()
            .map(|list| list.clone())
            .unwrap_or_default()
    }

    /// Number of additional multiplexed shells currently active on this transport.
    #[must_use]
    pub fn active_additional_shells(&self) -> usize {
        self.inner.active_extra_shells.load(Ordering::SeqCst)
    }

    /// Asks the server for a `direct-tcpip` channel to `host:port`, to be read and
    /// written as a byte stream (R6).
    ///
    /// Nothing listens on this computer for it. The stream ends when the far end
    /// closes the channel or this connection ends; dropping it closes the channel. It
    /// does not keep the connection open. See [`crate::direct`].
    ///
    /// # Errors
    ///
    /// Returns [`ForwardFailure::CarrierLost`](crate::ForwardFailure::CarrierLost) when
    /// the connection is already closed.
    pub fn open_direct_tcpip(
        &self,
        host: impl Into<String>,
        port: u16,
    ) -> Result<crate::DirectTcpOpening, crate::ForwardFailure> {
        if !self.is_alive() {
            return Err(crate::ForwardFailure::CarrierLost);
        }
        crate::DirectTcpOpening::request(&self.inner.commands, host, port)
    }

    /// Opens an independent multiplexed [`SftpClient`](crate::SftpClient) over this
    /// authenticated SSH transport (R7).
    ///
    /// Works identically for direct [`RemoteSession`] and multi-hop
    /// [`ChainSession`](crate::ChainSession) transports by sending [`Command::Sftp`] to
    /// the existing SSH connection loop without touching Vault credentials or disturbing
    /// the file-browser UI's [`FileLink`] state.
    ///
    /// # Errors
    ///
    /// Returns [`shellune_core::BrowseFailure::ConnectionLost`] if the transport is already
    /// closed or drops before the channel opens, or [`shellune_core::BrowseFailure::Unavailable`]
    /// if the server refuses or does not answer the SFTP subsystem handshake.
    pub async fn open_sftp(&self) -> Result<crate::sftp::SftpClient, shellune_core::BrowseFailure> {
        if !self.is_alive() {
            return Err(shellune_core::BrowseFailure::ConnectionLost {
                reason: "the SSH connection is no longer open".to_owned(),
            });
        }
        crate::sftp::SftpClient::open(&self.inner.commands).await
    }

    /// Runs a single non-interactive remote command on an independent SSH `exec` channel
    /// with strict timeout and byte limits (R1, R2).
    ///
    /// The `exec` channel is opened asynchronously off the connection's command loop so a
    /// slow or unresponsive server never stalls primary PTY I/O or SFTP requests.
    ///
    /// # Errors
    ///
    /// Returns [`ExecError::ConnectionLost`] if the transport is closed or drops mid-call,
    /// [`ExecError::Unavailable`] if the server refuses to open or execute the channel, or
    /// [`ExecError::Timeout`] if the command does not finish within `timeout`.
    pub async fn exec_bounded(
        &self,
        command: &str,
        stdin: Option<&[u8]>,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<ExecOutput, ExecError> {
        self.exec_bounded_inner(command, stdin, timeout, max_bytes, None)
            .await
    }

    /// Runs a bounded non-interactive remote command with cooperative cancellation (R1, R2).
    ///
    /// Identical to [`Self::exec_bounded`], except firing `cancel` immediately aborts the
    /// remote channel and returns [`ExecError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`ExecError::Cancelled`] when `cancel` fires before completion, or any of
    /// the errors documented on [`Self::exec_bounded`].
    pub async fn exec_bounded_cancellable(
        &self,
        command: &str,
        stdin: Option<&[u8]>,
        timeout: Duration,
        max_bytes: usize,
        cancel: &crate::transport::Cancel,
    ) -> Result<ExecOutput, ExecError> {
        self.exec_bounded_inner(command, stdin, timeout, max_bytes, Some(cancel))
            .await
    }

    async fn exec_bounded_inner(
        &self,
        command: &str,
        stdin: Option<&[u8]>,
        timeout: Duration,
        max_bytes: usize,
        cancel: Option<&crate::transport::Cancel>,
    ) -> Result<ExecOutput, ExecError> {
        if cancel.is_some_and(crate::transport::Cancel::is_cancelled) {
            return Err(ExecError::Cancelled);
        }
        if !self.is_alive() {
            return Err(ExecError::ConnectionLost(
                "the SSH connection is no longer open".to_owned(),
            ));
        }
        if timeout.is_zero() {
            return Err(ExecError::Timeout(timeout));
        }

        let deadline = tokio::time::Instant::now() + timeout;
        let (reply, answer) = oneshot::channel();
        self.inner
            .commands
            .send(Command::Exec {
                command: command.to_owned(),
                reply,
            })
            .map_err(|_| {
                ExecError::ConnectionLost("the SSH connection is no longer open".to_owned())
            })?;

        let channel_result = tokio::select! {
            biased;
            () = async {
                if let Some(cancel) = cancel {
                    cancel.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Err(ExecError::Cancelled),
            () = self.inner.stop.cancelled() => {
                return Err(ExecError::ConnectionLost(
                    "the SSH connection closed while opening exec channel".to_owned(),
                ));
            }
            () = tokio::time::sleep_until(deadline) => return Err(ExecError::Timeout(timeout)),
            result = answer => match result {
                Ok(opened) => opened,
                Err(_) => {
                    return Err(ExecError::ConnectionLost(
                        "the SSH connection ended before the command started".to_owned(),
                    ));
                }
            },
        };

        let channel = channel_result.map_err(|failure| match failure {
            ChannelFailure::Unavailable { reason } => ExecError::Unavailable(reason),
            ChannelFailure::Lost { reason } => ExecError::ConnectionLost(reason),
        })?;

        let (mut read, write) = channel.split();
        let write = Arc::new(write);
        let stdin_writer = Arc::clone(&write);
        let stdin_bytes = stdin.map(|bytes| bytes.to_vec());
        let stdin_task = tokio::spawn(async move {
            if let Some(bytes) = stdin_bytes {
                const STDIN_CHUNK: usize = 32 * 1024;
                for chunk in bytes.chunks(STDIN_CHUNK) {
                    if stdin_writer.data(chunk).await.is_err() {
                        return;
                    }
                }
            }
            let _ = stdin_writer.eof().await;
        });

        struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                if let Some(handle) = self.0.take() {
                    handle.abort();
                }
            }
        }
        let mut stdin_guard = AbortOnDrop(Some(stdin_task));

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_status: Option<u32> = None;
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;
        let mut saw_close = false;

        loop {
            let next = tokio::select! {
                biased;
                () = async {
                    if let Some(cancel) = cancel {
                        cancel.cancelled().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    drop(stdin_guard);
                    let _ = write.close().await;
                    return Err(ExecError::Cancelled);
                }
                () = self.inner.stop.cancelled() => {
                    drop(stdin_guard);
                    let _ = write.close().await;
                    return Err(ExecError::ConnectionLost(
                        "the SSH connection closed while running command".to_owned(),
                    ));
                }
                () = tokio::time::sleep_until(deadline) => {
                    drop(stdin_guard);
                    let _ = write.close().await;
                    return Err(ExecError::Timeout(timeout));
                }
                message = read.wait() => message,
            };

            match next {
                Some(ChannelMsg::Data { data }) => {
                    if append_bounded_output(&mut stdout, &stderr, &data, max_bytes) {
                        stdout_truncated = true;
                        let _ = write.close().await;
                        break;
                    }
                }
                Some(ChannelMsg::ExtendedData { data, ext }) => {
                    if ext == 1 {
                        if append_bounded_output(&mut stderr, &stdout, &data, max_bytes) {
                            stderr_truncated = true;
                            let _ = write.close().await;
                            break;
                        }
                    } else if append_bounded_output(&mut stdout, &stderr, &data, max_bytes) {
                        stdout_truncated = true;
                        let _ = write.close().await;
                        break;
                    }
                }
                Some(ChannelMsg::ExitStatus {
                    exit_status: status,
                }) => {
                    exit_status = Some(status);
                }
                Some(ChannelMsg::Failure) => {
                    drop(stdin_guard);
                    let _ = write.close().await;
                    return Err(ExecError::Unavailable(
                        "the server refused the exec request".to_owned(),
                    ));
                }
                Some(ChannelMsg::Eof) => {}
                Some(ChannelMsg::Close) => {
                    saw_close = true;
                    break;
                }
                None => break,
                Some(_) => {}
            }
        }

        if let Some(handle) = stdin_guard.0.take() {
            handle.abort();
        }
        let truncated = stdout_truncated || stderr_truncated;
        if !saw_close && !truncated && (!self.is_alive() || exit_status.is_none()) {
            return Err(ExecError::ConnectionLost(
                "the SSH connection closed while running command".to_owned(),
            ));
        }
        Ok(ExecOutput {
            stdout,
            stderr,
            exit_status,
            stdout_truncated,
            stderr_truncated,
        })
    }

    /// Opens a sibling PTY shell channel over this existing SSH transport (R10).
    ///
    /// Returns immediately with a [`ShellSession`] that delivers
    /// [`RemoteEvent::Connected`] once the server accepts the new PTY/shell channel
    /// (or [`RemoteEvent::Failed`] with [`ConnectError::PtyRejected`] if the server
    /// refuses due to `MaxSessions` or a dropped connection).
    ///
    /// # Errors
    ///
    /// Returns an error immediately if the transport is already closed.
    pub fn open_additional_shell(
        &self,
        size: PtySize,
        term: Option<&str>,
    ) -> Result<ShellSession, String> {
        if !self.is_alive() {
            return Err("the SSH connection is no longer open".to_owned());
        }
        let shell_id = self.inner.next_shell_id.fetch_add(1, Ordering::Relaxed);
        let size = size.clamped();
        let term = term.unwrap_or(TERM_VALUE).to_owned();
        let (shell_tx, shell_rx) = unbounded_channel();
        let (events_tx, events_rx) = crate::output::channel();
        self.inner
            .commands
            .send(Command::OpenShell {
                size,
                term,
                commands: shell_rx,
                events: events_tx,
            })
            .map_err(|_| "the SSH connection is no longer open".to_owned())?;
        Ok(ShellSession {
            shell_id,
            input_budget: Default::default(),
            commands: shell_tx,
            events: events_rx,
            size,
            closed: false,
            transport: Some(self.clone()),
        })
    }
}

/// Bounded output produced by [`SharedSshTransport::exec_bounded`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOutput {
    /// Captured standard output bytes (bounded by `max_bytes`).
    pub stdout: Vec<u8>,
    /// Captured standard error bytes (bounded by `max_bytes`).
    pub stderr: Vec<u8>,
    /// Exit status reported by the remote process, when available.
    pub exit_status: Option<u32>,
    /// Whether standard output exceeded `max_bytes` and was truncated.
    pub stdout_truncated: bool,
    /// Whether standard error exceeded `max_bytes` and was truncated.
    pub stderr_truncated: bool,
}

impl ExecOutput {
    /// Standard output decoded as lossy UTF-8.
    #[must_use]
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Standard error decoded as lossy UTF-8.
    #[must_use]
    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Whether either stream was truncated to stay within `max_bytes`.
    #[must_use]
    pub const fn truncated(&self) -> bool {
        self.stdout_truncated || self.stderr_truncated
    }

    /// Whether the remote command exited cleanly with status code `0`.
    #[must_use]
    pub const fn succeeded(&self) -> bool {
        matches!(self.exit_status, Some(0))
    }
}

/// Failure returned by [`SharedSshTransport::exec_bounded`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecError {
    /// The underlying SSH transport was closed or dropped before completion.
    ConnectionLost(String),
    /// The server refused to open or execute the command channel.
    Unavailable(String),
    /// The command exceeded its timeout budget.
    Timeout(Duration),
    /// The caller cancelled the command before completion.
    Cancelled,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectionLost(reason) => write!(formatter, "SSH connection lost: {reason}"),
            Self::Unavailable(reason) => write!(formatter, "remote exec unavailable: {reason}"),
            Self::Timeout(duration) => write!(
                formatter,
                "remote command timed out after {} ms",
                duration.as_millis()
            ),
            Self::Cancelled => write!(formatter, "remote command cancelled"),
        }
    }
}

impl std::error::Error for ExecError {}

/// Appends `data` into `target` while keeping `target.len() + other.len() <= max_bytes`.
/// Returns `true` when `data` exceeded the remaining budget and had to be truncated.
fn append_bounded_output(
    target: &mut Vec<u8>,
    other: &[u8],
    data: &[u8],
    max_bytes: usize,
) -> bool {
    let used = target.len().saturating_add(other.len());
    let remaining = max_bytes.saturating_sub(used);
    if data.len() <= remaining {
        target.extend_from_slice(data);
        false
    } else {
        target.extend_from_slice(&data[..remaining]);
        true
    }
}

/// One additional multiplexed shell channel running over a [`SharedSshTransport`] (R10).
///
/// Closing or dropping a `ShellSession` closes only its own SSH channel and never
/// disconnects sibling shells, SFTP, transfers, or port forwards unless this was the
/// final holder of the underlying transport.
pub struct ShellSession {
    shell_id: u64,
    input_budget: shellune_core::io_budget::InputBudget,
    commands: UnboundedSender<ShellCommand>,
    events: crate::output::Receiver<RemoteEvent>,
    size: PtySize,
    closed: bool,
    transport: Option<SharedSshTransport>,
}

impl ShellSession {
    /// Unique identifier of this multiplexed shell within its transport.
    #[must_use]
    pub fn shell_id(&self) -> u64 {
        self.shell_id
    }

    /// Sends bytes to this multiplexed shell.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.try_write(bytes)? {
            Ok(())
        } else {
            Err("terminal input buffer is full; input was not sent".to_owned())
        }
    }

    /// Queues input without blocking.
    pub fn try_write(&mut self, bytes: &[u8]) -> Result<bool, String> {
        if self.closed || self.commands.is_closed() {
            return Err("the SSH shell channel is no longer open".to_owned());
        }
        if bytes.is_empty() {
            return Ok(true);
        }
        let Some(chunk) = self.input_budget.reserve(bytes) else {
            return Ok(false);
        };
        self.commands
            .send(ShellCommand::Write(chunk))
            .map(|()| true)
            .map_err(|_| "the SSH shell channel is no longer open".to_owned())
    }

    /// Notifies the remote shell of a new terminal size.
    pub fn resize(&mut self, size: PtySize) -> Result<(), String> {
        let size = size.clamped();
        if size == self.size {
            return Ok(());
        }
        self.size = size;
        self.commands
            .send(ShellCommand::Resize(size))
            .map_err(|_| "the SSH shell channel is no longer open".to_owned())
    }

    /// Wakeup signal for the pane consuming this shell's events.
    pub fn output_ready(&self) -> crate::OutputReady {
        self.events.output_ready()
    }

    /// Drains pending events for this shell.
    pub fn drain(&mut self) -> Vec<RemoteEvent> {
        self.events.drain()
    }

    /// Last reported PTY size.
    #[must_use]
    pub fn size(&self) -> PtySize {
        self.size
    }

    /// Shared transport backing this shell, allowing further pane splits.
    #[must_use]
    pub fn shared_transport(&self) -> Option<SharedSshTransport> {
        self.transport.clone()
    }

    /// Per-hop negotiated security telemetry of the underlying transport.
    #[must_use]
    pub fn negotiated_security(&self) -> Vec<NegotiatedSecurity> {
        self.transport
            .as_ref()
            .map(SharedSshTransport::negotiated_security)
            .unwrap_or_default()
    }

    /// Closes this shell channel without disturbing sibling shells, SFTP, or forwards.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let _ = self.commands.send(ShellCommand::Close);
        if let Some(transport) = self.transport.take() {
            let _ = transport.release();
        }
    }

    /// Whether [`Self::close`] has been called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

impl Drop for ShellSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Spawns an independent task driving one additional multiplexed shell channel over `handle`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_additional_shell<H: client::Handler + 'static>(
    handle: Arc<client::Handle<H>>,
    shell_requests: Arc<ShellRequestQueue>,
    active_extra_shells: Arc<AtomicUsize>,
    mut carrier_lost: watch::Receiver<Option<String>>,
    size: PtySize,
    term: String,
    mut commands: UnboundedReceiver<ShellCommand>,
    events: crate::output::Sender<RemoteEvent>,
) {
    active_extra_shells.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        struct Guard(Arc<AtomicUsize>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _guard = Guard(active_extra_shells);

        let channel = match handle.channel_open_session().await {
            Ok(channel) => channel,
            Err(error) => {
                let _ = events.send(RemoteEvent::Failed(ConnectError::PtyRejected {
                    reason: format!("could not open an additional shell channel: {error}"),
                }));
                return;
            }
        };
        let channel_num = channel.id().number();
        shell_requests.begin_shell(channel_num);

        let size = size.clamped();
        shell_requests.push(channel_num, ShellRequest::Pty);
        if let Err(error) = channel
            .request_pty(
                true,
                &term,
                size.cols,
                size.rows,
                u32::from(size.pixel_width),
                u32::from(size.pixel_height),
                &[] as &[(russh::Pty, u32)],
            )
            .await
        {
            shell_requests.finish_channel(channel_num);
            let _ = events.send(RemoteEvent::Failed(ConnectError::PtyRejected {
                reason: error.to_string(),
            }));
            return;
        }
        shell_requests.push(channel_num, ShellRequest::Shell);
        if let Err(error) = channel.request_shell(true).await {
            shell_requests.finish_channel(channel_num);
            let _ = events.send(RemoteEvent::Failed(ConnectError::PtyRejected {
                reason: error.to_string(),
            }));
            return;
        }

        if events.send(RemoteEvent::Connected).is_err() {
            let _ = channel.eof().await;
            let _ = channel.close().await;
            shell_requests.finish_channel(channel_num);
            return;
        }

        let (mut read_half, write_half) = channel.split();
        let write_half = Arc::new(write_half);
        let (input, mut input_task) = crate::input::writer(Arc::clone(&write_half));
        let mut exit_code: Option<u32> = None;

        loop {
            tokio::select! {
                biased;
                changed = carrier_lost.changed() => {
                    if changed.is_err() || carrier_lost.borrow().is_some() {
                        let _ = events.send(RemoteEvent::Failed(ConnectError::Disconnected {
                            reason: disconnect_detail(&carrier_lost),
                        }));
                        break;
                    }
                }
                result = &mut input_task => {
                    let reason = match result {
                        Ok(Err(reason)) => reason,
                        _ => "the SSH input worker stopped".to_owned(),
                    };
                    let _ = events.send(RemoteEvent::Failed(ConnectError::Disconnected { reason }));
                    break;
                }
                command = commands.recv() => match command {
                    Some(ShellCommand::Write(chunk)) => {
                        if let Err(error) = input.send(chunk) {
                            let _ = events.send(RemoteEvent::Failed(ConnectError::Disconnected {
                                reason: error.to_string(),
                            }));
                            break;
                        }
                    }
                    Some(ShellCommand::Resize(next)) => {
                        if let Err(error) = write_half
                            .window_change(
                                next.cols,
                                next.rows,
                                u32::from(next.pixel_width),
                                u32::from(next.pixel_height),
                            )
                            .await
                        {
                            let _ = events.send(RemoteEvent::Failed(ConnectError::Disconnected {
                                reason: error.to_string(),
                            }));
                            break;
                        }
                    }
                    Some(ShellCommand::Close) | None => {
                        let _ = write_half.eof().await;
                        let _ = write_half.close().await;
                        break;
                    }
                },
                message = read_half.wait() => match message {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        if events.data(&data, RemoteEvent::Data).await.is_err() {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            break;
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => {
                        let _ = events.send(RemoteEvent::Exited { code: exit_code });
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        shell_requests.finish_channel(channel_num);
    });
}

/// The longest a close waits for the connection worker to confirm its end (R7).
///
/// The worker abandons a stalled socket a quarter of a second after the close is
/// signalled, so a healthy confirmation arrives well inside a second. A worker
/// that outlives the bound is stuck underneath the system, not busy: the session
/// is disconnected locally either way, and the close says what it could not
/// confirm instead of vanishing silently.
const CLOSE_ACK_TIMEOUT: Duration = Duration::from_secs(1);

/// The deadline the default connection policy uses for the machine part of an attempt.
///
/// It is a deadline for work no one has to think about: dialling, the key exchange
/// and the moment the server identity is known. Once the user is asked about an
/// unknown identity the clock is stopped, because the decision is theirs and no
/// deadline of ours may overrule it; a session that is still waiting for that answer
/// is reported as undecided, never as a timeout.
///
/// A host or the global preferences may choose another value (R20); this constant is
/// the value that applies when neither did, and it is the same number
/// [`shellune_core::ConnectionDefaults::default`] carries.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS as u64);

/// The keepalive interval the default connection policy probes at (R20).
///
/// No connection is dialled with this constant any more: a session uses the policy it
/// was handed, which is this value for a host that says nothing. It stays public
/// because it is the documented default a reader compares a saved choice against.
pub const KEEPALIVE_INTERVAL: Duration =
    Duration::from_secs(DEFAULT_KEEPALIVE_INTERVAL_SECS as u64);

/// The SSH library configuration one resolved policy produces (R20).
///
/// A direct session and every hop of a jump chain build their configuration here, so
/// the two paths cannot drift: an interval the user chose is the interval each hop
/// probes at, and a switched-off keepalive is `None` rather than a library default
/// nobody can see.
///
/// The inactivity timeout is written from the policy on purpose, and the policy always
/// answers `None`: that field closes a session which is merely quiet, while a healthy
/// idle shell is exactly that. Keepalive is the probe that tells a quiet link from a
/// dead one.
#[must_use]
pub fn client_config(policy: &ConnectionPolicy) -> client::Config {
    security::client_config_with_profile(policy, SshSecurityProfile::Modern)
}

pub(crate) fn disconnect_detail(lost: &tokio::sync::watch::Receiver<Option<String>>) -> String {
    lost.borrow()
        .clone()
        .unwrap_or_else(|| "the SSH connection closed".to_owned())
}

/// Size of a remote pseudo terminal, in characters and optional pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtySize {
    /// Columns.
    pub cols: u32,
    /// Rows.
    pub rows: u32,
    /// Viewport grid width in pixels, or `0` before layout.
    pub pixel_width: u16,
    /// Viewport grid height in pixels, or `0` before layout.
    pub pixel_height: u16,
}

impl PtySize {
    /// Largest size a server is asked for.
    pub const MAX: u32 = 1000;

    /// A size, kept inside the range a terminal server accepts, with `0x0` pixels until laid out.
    #[must_use]
    pub fn new(cols: u32, rows: u32) -> Self {
        Self {
            cols: cols.clamp(1, Self::MAX),
            rows: rows.clamp(1, Self::MAX),
            pixel_width: 0,
            pixel_height: 0,
        }
    }

    /// The same character size with explicit pixel dimensions attached.
    #[must_use]
    pub fn with_pixels(self, pixel_width: u16, pixel_height: u16) -> Self {
        Self {
            pixel_width,
            pixel_height,
            ..self
        }
    }

    /// This size clamped to the character range a server accepts while keeping its pixel size.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self::new(self.cols, self.rows).with_pixels(self.pixel_width, self.pixel_height)
    }
}

impl Default for PtySize {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// What the user answered when the shell asked about an unknown identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustAnswer {
    /// The fingerprint was compared and accepted.
    Accept,
    /// The identity was refused, and nothing is stored.
    Reject,
}

/// How far a handshake got, as far as the connect deadline is concerned.
///
/// The attempt moves through these three stages once, in this order, and the
/// deadline only applies during the first: everything after it is the user's work or
/// the consequence of the user's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandshakeStage {
    /// TCP and the key exchange, before anything is asked of the user.
    Machine = 0,
    /// The identity question is on its way to the user; no deadline applies.
    WaitingForUser = 1,
    /// The user decided, or no decision was needed. Nothing here is timed out.
    UserDecided = 2,
}

/// The stage of the handshake, shared between the deadline and the handler.
///
/// The handler runs inside the connect future the deadline wraps, so it can only
/// report progress through a value like this one.
#[derive(Debug, Default)]
pub(crate) struct HandshakeProgress {
    stage: AtomicU8,
}

impl HandshakeProgress {
    pub(crate) fn stage(&self) -> HandshakeStage {
        match self.stage.load(Ordering::SeqCst) {
            1 => HandshakeStage::WaitingForUser,
            2 => HandshakeStage::UserDecided,
            _ => HandshakeStage::Machine,
        }
    }

    pub(crate) fn set(&self, stage: HandshakeStage) {
        self.stage.store(stage as u8, Ordering::SeqCst);
    }
}

/// Everything one attempt needs.
pub struct ConnectRequest {
    /// Host name or address, as saved.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Login user.
    pub user: String,
    /// The one method this attempt uses.
    pub auth: AuthMethod,
    /// Initial terminal size.
    pub size: PtySize,
    /// What the trust records say about this host before the attempt.
    pub known: KnownHostKey,
    /// What this attempt is dialled with: keepalive and the connect deadline (R20).
    ///
    /// [ConnectionPolicy::default] unless the caller resolved a host's choice against
    /// the global defaults. The policy is what reaches the SSH library, so a choice the
    /// window shows is the choice this session actually uses.
    pub policy: ConnectionPolicy,
    /// Whether this connection opens a shell. A pure forward leaves it false.
    open_shell: bool,
    /// How this attempt forwards X11 to the local display (R11).
    ///
    /// Off unless the caller says otherwise: an attempt that never asked for a
    /// display channel is what every session did before X11 forwarding existed.
    x11: X11Forwarding,
    /// Whether this session explicitly requests SSH agent forwarding (R1).
    ///
    /// Off by default so a server never gains access to local agent keys unless
    /// explicitly enabled on the target host.
    forward_agent: bool,
    /// Timeout for answering one `keyboard-interactive` authentication challenge.
    auth_challenge_timeout: Duration,
    /// Whether the connection asks the server which system it runs, once the shell is
    /// up (see [`crate::platform`]).
    probe_platform: bool,
    /// Optional multi-algorithm host trust set overriding legacy `known` (R3).
    known_keys: Option<KnownHostKeys>,
    /// SSH transport security profile controlling preferred KEX/cipher/MAC/hostkey lists (R2).
    security_profile: SshSecurityProfile,
}

impl ConnectRequest {
    /// Builds a request.
    #[must_use]
    pub fn new(
        host: impl Into<String>,
        port: u16,
        user: impl Into<String>,
        auth: AuthMethod,
        size: PtySize,
        known: KnownHostKey,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            user: user.into(),
            auth,
            size,
            known,
            policy: ConnectionPolicy::default(),
            open_shell: true,
            x11: X11Forwarding::Off,
            forward_agent: false,
            auth_challenge_timeout: AUTH_CHALLENGE_TIMEOUT,
            probe_platform: false,
            known_keys: None,
            security_profile: SshSecurityProfile::Modern,
        }
    }

    /// Attaches a multi-algorithm [`KnownHostKeys`] trust set for this attempt (R3).
    #[must_use]
    pub fn with_known_keys(mut self, known_keys: KnownHostKeys) -> Self {
        self.known_keys = Some(known_keys);
        self
    }

    /// Selects the SSH transport security profile for this attempt (R2).
    #[must_use]
    pub fn with_security_profile(mut self, profile: SshSecurityProfile) -> Self {
        self.security_profile = profile;
        self
    }

    /// Effective multi-algorithm host trust set for this request.
    #[must_use]
    pub fn effective_known_keys(&self) -> KnownHostKeys {
        self.known_keys
            .clone()
            .unwrap_or_else(|| KnownHostKeys::from(self.known.clone()))
    }

    /// Effective SSH transport security profile for this request.
    #[must_use]
    pub fn security_profile(&self) -> SshSecurityProfile {
        self.security_profile
    }

    /// The same connection without a shell channel.
    ///
    /// Authentication and host trust stay the same. The session reports
    /// [`RemoteEvent::Connected`] when those succeed and then only carries
    /// forwarding, SFTP and transfers.
    #[must_use]
    pub fn without_shell(mut self) -> Self {
        self.open_shell = false;
        self
    }

    /// The same request, asking the server for X11 forwarding.
    ///
    /// The mode belongs to this attempt alone and is not stored on a host record.
    #[must_use]
    pub fn with_x11(mut self, mode: X11Forwarding) -> Self {
        self.x11 = mode;
        self
    }

    /// The same request, opting into SSH agent forwarding for this session (R1).
    #[must_use]
    pub fn with_forward_agent(mut self, enabled: bool) -> Self {
        self.forward_agent = enabled;
        self
    }

    /// The same request with a custom timeout for `keyboard-interactive` prompts.
    #[must_use]
    pub fn with_auth_challenge_timeout(mut self, timeout: Duration) -> Self {
        self.auth_challenge_timeout = timeout;
        self
    }

    /// The same request, asking the server which operating system it runs once the
    /// shell is up; the answer arrives as [`RemoteEvent::Platform`].
    #[must_use]
    pub fn with_platform_probe(mut self, on: bool) -> Self {
        self.probe_platform = on;
        self
    }

    /// The same request with another deadline for the machine part.
    ///
    /// Only the deadline changes; the keepalive stays what the policy already said.
    /// A test uses this so it does not wait twenty real seconds, and the window uses
    /// the policy builder below when a host or the preferences chose a value.
    #[must_use]
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.policy = self.policy.with_connect_timeout(timeout);
        self
    }

    /// The same request with a resolved connection policy (R20).
    ///
    /// The policy carries the keepalive and the deadline together, because they are
    /// one answer to one question: this is how the attempt should treat a quiet link.
    #[must_use]
    pub fn with_connection_policy(mut self, policy: ConnectionPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The address the attempt dials, in the form error messages use.
    #[must_use]
    pub fn target(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

/// Something that happened on the way to, or inside, a remote session.
#[derive(Debug)]
pub enum RemoteEvent {
    /// The server identity is unknown and the user has to decide.
    HostKeyPrompt(HostKeyPrompt),
    /// The server asked for interactive authentication responses (`keyboard-interactive`).
    AuthChallenge(AuthChallenge),
    /// Authentication succeeded and the remote shell is running.
    Connected,
    /// Bytes the remote shell produced.
    Data(Vec<u8>),
    /// The remote shell ended.
    Exited {
        /// Exit status, when the server reported one.
        code: Option<u32>,
    },
    /// What this session's X11 forwarding is doing (R11).
    ///
    /// A failure here is a status, not a session failure: the shell keeps working
    /// without a forwarded display.
    X11(X11Status),
    /// What this session's SSH agent forwarding is doing (R1).
    ///
    /// A failure here is a status, not a session failure: the shell keeps working
    /// without agent forwarding.
    AgentForward(AgentForwardStatus),
    /// The operating system the server runs, as one of [`crate::platform::KNOWN`]'s
    /// identifiers, when the request asked for it and the server said (see
    /// [`ConnectRequest::with_platform_probe`]).
    Platform(String),
    /// The attempt failed, or a live session stopped.
    Failed(ConnectError),
}

/// What the window tells the connection thread to do.
pub(crate) enum Command {
    Write(shellune_core::io_budget::InputChunk),
    Resize(PtySize),
    /// Closes only the primary shell channel, keeping the underlying transport alive
    /// when sibling shells, SFTP, or forwards still hold a [`SharedSshTransport`].
    ClosePrimaryShell,
    /// Tears down the entire SSH transport (used when the final holder closes).
    Close,
    /// Opens an additional multiplexed PTY shell channel on this transport (R10).
    OpenShell {
        size: PtySize,
        term: String,
        commands: UnboundedReceiver<ShellCommand>,
        events: crate::output::Sender<RemoteEvent>,
    },
    /// Open an SFTP subsystem channel for the file browser of this connection.
    ///
    /// The channel is opened here because this loop is the only owner of the
    /// connection handle; the answer is dropped unanswered when the loop ends, which
    /// is how a browser waiting for it learns the connection is gone.
    Sftp(oneshot::Sender<Result<Channel<client::Msg>, ChannelFailure>>),
    /// Open a session channel that runs one remote command.
    ///
    /// The traditional SCP copy needs this: the server runs its own `scp` and the
    /// channel carries that program's control records. The command text is built and
    /// quoted where the paths are known, and nothing else is ever run through it.
    Exec {
        /// The one command line, already quoted for the remote shell.
        command: String,
        /// Where the opened channel is sent.
        reply: oneshot::Sender<Result<Channel<client::Msg>, ChannelFailure>>,
    },
    /// Start or stop one forwarding rule on this connection.
    Forward(forwarding::ForwardCommand),
    /// Open one `direct-tcpip` channel for a listener that is already up.
    ///
    /// The accept loop cannot open the channel itself: this task owns the
    /// connection handle. The reply is how that loop learns the result.
    DirectTcp {
        /// Target host, as the client asked for it.
        host: String,
        /// Target port.
        port: u32,
        /// Address the local socket saw the client on.
        origin_host: String,
        /// Port the local socket saw the client on.
        origin_port: u32,
        /// Where the opened channel is sent.
        reply: oneshot::Sender<Result<Channel<client::Msg>, russh::Error>>,
    },
    /// Open one `direct-tcpip` channel that the caller reads and writes as a byte
    /// stream (R6).
    ///
    /// Nothing listens on this computer for it: the channel is pumped on this
    /// connection's runtime into an in-memory pipe, and the caller holds the other
    /// end. See [`crate::direct`].
    OpenStream {
        /// Target host, as the server is asked to reach it.
        host: String,
        /// Target port.
        port: u16,
        /// Where the stream, or the reason there is none, is sent.
        reply:
            oneshot::Sender<Result<crate::transport::IoStream, crate::forwarding::ForwardFailure>>,
    },
}

/// A remote session, from the first handshake to its last byte.
pub struct RemoteSession {
    input_budget: shellune_core::io_budget::InputBudget,
    commands: UnboundedSender<Command>,
    decisions: UnboundedSender<TrustAnswer>,
    /// Delivers answers (or cancellation) to an open `keyboard-interactive` prompt.
    challenge: Arc<ChallengeSlot>,
    /// Tells the attempt to stop waiting for an answer it will never get.
    cancelled: UnboundedSender<()>,
    events: crate::output::Receiver<RemoteEvent>,
    size: PtySize,
    closed: bool,
    /// Reference-counted transport keeping the worker, SSH handle, SFTP, forwards,
    /// and any sibling multiplexed shells alive until the final holder drops (R10).
    transport: Option<SharedSshTransport>,
    /// Per-hop negotiated security telemetry captured from `Handler::kex_done` (R2).
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
    /// What the close could not confirm, in the order it happened (R7).
    close_notes: Vec<String>,
    /// The browsable side of this connection, until a file view takes it.
    files: Option<FileLink>,
    /// The transfer side of this connection, until the window takes it.
    transfers: Option<TransferLink>,
    /// The forwarding side of this connection, until the window takes it.
    forwards: Option<ForwardLink>,
}

impl RemoteSession {
    /// Starts connecting on a background thread.
    ///
    /// The call returns immediately: the attempt reports through
    /// [RemoteSession::drain], so the window never waits for the network.
    #[must_use]
    pub fn connect(request: ConnectRequest) -> Self {
        let (commands, command_rx) = unbounded_channel();
        let (events, event_rx) = crate::output::channel();
        let (decisions, decision_rx) = unbounded_channel();
        let (cancelled, cancel_rx) = unbounded_channel();
        let challenge = Arc::new(ChallengeSlot::new());
        // The file browser of this connection: requests go to the connection thread,
        // answers come back here. Both exist before the connection does, so a file
        // view opened at any point has somewhere to ask and somewhere to listen.
        let (file_link, files) = sftp::channel();
        // The transfer tasks of this connection: the window sends commands, the tasks
        // report progress and outcomes with the identifier of the task they belong to.
        let (transfer_commands, transfer_command_rx) = unbounded_channel();
        let (transfer_events, transfer_event_rx) = unbounded_channel();
        let transfers = transfer::Wiring {
            commands: transfer_command_rx,
            events: transfer_events,
        };
        let (forward_link, forward_events, forward_gate) = forwarding::channel(commands.clone());
        // The X11 side exists before the connection does: the handler has to know it
        // before a server can open the first display channel.
        let (x11_gate, x11_events) = X11Gate::channel(request.x11);
        let (agent_forward_gate, agent_forward_events) =
            AgentForwardGate::channel(request.forward_agent, agent::default_kind());
        let size = request.size.clamped();
        // The file browser asks the loop for its channel through the same command
        // channel the terminal uses, so it needs a sender of its own.
        let open_commands = commands.clone();

        let failure_sender = events.clone();
        let stop = crate::transport::Cancel::new();
        let worker_stop = stop.clone();
        let challenge_worker = Arc::clone(&challenge);
        let challenge_cancel = stop.clone();
        let target = request.target();
        let negotiated = Arc::new(Mutex::new(Vec::<NegotiatedSecurity>::new()));
        let worker_negotiated = Arc::clone(&negotiated);
        let active_extra_shells = Arc::new(AtomicUsize::new(0));
        let worker_extra_shells = Arc::clone(&active_extra_shells);
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = Arc::clone(&alive);
        let primary_released = Arc::new(AtomicBool::new(false));
        let worker_primary_released = Arc::clone(&primary_released);
        let (weak_tx, weak_rx) = oneshot::channel::<Weak<SharedTransportInner>>();
        let worker = thread::Builder::new()
            .name("shellune-ssh".to_owned())
            .spawn(move || {
                let transport_weak = weak_rx.blocking_recv().unwrap_or_else(|_| Weak::new());
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();
                let Ok(runtime) = runtime else {
                    worker_alive.store(false, Ordering::SeqCst);
                    let _ = failure_sender.send(RemoteEvent::Failed(ConnectError::Unreachable {
                        reason: "the SSH runtime could not be started".to_owned(),
                    }));
                    return;
                };
                runtime.block_on(async move {
                    let running = run(
                        request,
                        Channels {
                            commands: command_rx,
                            events,
                            decisions: decision_rx,
                            challenge: challenge_worker,
                            challenge_cancel,
                            cancelled: cancel_rx,
                            files,
                            transfers,
                            forwards: forward_events,
                            gate: forward_gate,
                            x11: x11_gate,
                            x11_events,
                            agent_forward: agent_forward_gate,
                            agent_forward_events,
                            open: open_commands,
                            negotiated: worker_negotiated,
                            active_extra_shells: worker_extra_shells,
                            alive: Arc::clone(&worker_alive),
                            primary_released: worker_primary_released,
                            transport_weak,
                        },
                    );
                    tokio::pin!(running);
                    tokio::select! {
                        _ = &mut running => {},
                        _ = worker_stop.cancelled() => {
                            // Let trust cancellation and orderly disconnect report their
                            // result, but never wait on a stalled socket indefinitely.
                            let _ = tokio::time::timeout(Duration::from_millis(250), &mut running).await;
                        }
                    }
                    worker_alive.store(false, Ordering::SeqCst);
                });
            })
            .expect("the SSH thread can be created");

        let transport = SharedSshTransport::new(Arc::new(SharedTransportInner::new(
            commands.clone(),
            stop,
            Some(worker),
            target,
            CLOSE_ACK_TIMEOUT,
            "connection",
            Arc::clone(&negotiated),
            active_extra_shells,
            alive,
            primary_released,
        )));
        let _ = weak_tx.send(transport.downgrade());

        Self {
            input_budget: Default::default(),
            commands,
            decisions,
            challenge,
            cancelled,
            events: event_rx,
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

    /// Reference-counted handle to this session's underlying SSH transport (R10).
    #[must_use]
    pub fn shared_transport(&self) -> Option<SharedSshTransport> {
        self.transport.clone()
    }

    /// Opens an additional multiplexed PTY shell channel over this session's
    /// authenticated SSH transport (R10).
    ///
    /// # Errors
    ///
    /// Returns an error if the session or its underlying transport is already closed.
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

    /// Negotiated transport security telemetry captured from `Handler::kex_done` (R2).
    #[must_use]
    pub fn negotiated_security(&self) -> Option<NegotiatedSecurity> {
        self.negotiated
            .lock()
            .ok()
            .and_then(|list| list.first().cloned())
    }

    /// Takes the forwarding side of this connection, once.
    ///
    /// The rules then run on the connection that is already authenticated.
    /// None means the link was already taken, or the session has no server.
    pub fn take_forward_link(&mut self) -> Option<ForwardLink> {
        self.forwards.take()
    }

    /// Takes the transfer side of this connection.
    ///
    /// Taken once, by the window, for the same reason [`RemoteSession::take_file_link`]
    /// is: the transfers then run on the connection the shell already authenticated and
    /// never ask for credentials a second time. None means it was already taken.
    pub fn take_transfer_link(&mut self) -> Option<TransferLink> {
        self.transfers.take()
    }

    /// Takes the browsable side of this connection.
    ///
    /// It is taken once, by the window, before the terminal owns the session: the
    /// file view then keeps asking on this connection, which is why browsing a
    /// server never asks for credentials a second time. None means the link was
    /// already taken, or that the session was created without one.
    pub fn take_file_link(&mut self) -> Option<FileLink> {
        self.files.take()
    }

    /// Answers the question about an unknown identity.
    ///
    /// Returns whether the answer could be delivered. A caller that stores a trust
    /// record because of this answer must check the result: false means the question
    /// is no longer being asked — the attempt already ended, or it was closed — so
    /// the record would claim a decision no connection ever used.
    pub fn answer_host_key(&mut self, accept: bool) -> bool {
        if self.closed {
            return false;
        }
        let answer = if accept {
            TrustAnswer::Accept
        } else {
            TrustAnswer::Reject
        };
        self.decisions.send(answer).is_ok()
    }

    /// Answers an open `keyboard-interactive` authentication challenge, or cancels it (`None`).
    ///
    /// Responses are kept in memory as [`SecretString`] values and zeroized after handoff.
    /// Returns `false` when no challenge is waiting or the session is already closed.
    pub fn answer_auth_challenge(&mut self, responses: Option<Vec<SecretString>>) -> bool {
        if self.closed {
            return false;
        }
        self.challenge.answer(None, responses)
    }

    /// Sends bytes to the remote shell.
    ///
    /// # Errors
    ///
    /// Returns the reason when the connection thread is gone, which is the moment the
    /// caller must stop believing input still reaches the shell.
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

    /// Tells the remote shell the window changed size.
    ///
    /// # Errors
    ///
    /// Returns the reason when the connection thread is gone.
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

    /// A wakeup for the terminal pane consuming this session's events.
    pub fn output_ready(&self) -> crate::OutputReady {
        self.events.output_ready()
    }

    /// A bounded batch of pending events; poll again to consume remaining output.
    pub fn drain(&mut self) -> Vec<RemoteEvent> {
        self.events.drain()
    }

    /// The size the remote terminal was last told about.
    #[must_use]
    pub fn size(&self) -> PtySize {
        self.size
    }

    /// Ends the primary shell (and the underlying transport when no sibling shells
    /// or [`SharedSshTransport`] holders remain).
    ///
    /// Best effort on purpose: a session that already ended must not turn a clean
    /// close into an error the user has to read.
    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.challenge.close();
        // A form that closes while its identity question is on screen must also end
        // the question: otherwise the attempt keeps waiting for an answer nobody can
        // give any more, and the failure it eventually reports is a timeout for a
        // server that answered at once.
        let _ = self.cancelled.send(());
        // Mark the primary transport released before taking/dropping it so the
        // worker's holder check never suffers an off-by-one strong_count race.
        if let Some(transport) = self.transport.as_ref() {
            transport.mark_primary_released();
        }
        // Close only the primary shell first; if sibling shells or SharedSshTransport
        // holders remain, the underlying SSH connection stays alive.
        let _ = self.commands.send(Command::ClosePrimaryShell);
        if let Some(transport) = self.transport.take() {
            self.close_notes.extend(transport.release());
        }
    }

    /// What the close could not confirm, in the order it happened (R7).
    ///
    /// Empty means the worker ended inside the bound: the disconnect ran its
    /// course. Anything else - a worker that outlived the bound, one that panicked -
    /// is written here rather than hidden behind a close that looks clean.
    #[must_use]
    pub fn close_notes(&self) -> &[String] {
        &self.close_notes
    }

    /// Whether [RemoteSession::close] was called.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Opens one session channel that runs one command, for the batch runner (R19).
    ///
    /// The channel is opened by the connection's own loop, which is the only owner of
    /// the connection handle; the caller then drives the channel it was given. It is
    /// the same path the SCP copy takes, so a batch step cannot invent a second way to
    /// run a command, and a batch run inherits this session's trust decision,
    /// authentication and connection policy.
    pub(crate) fn open_exec(
        &mut self,
        command: String,
    ) -> Result<oneshot::Receiver<Result<Channel<client::Msg>, ChannelFailure>>, String> {
        if self.closed {
            return Err("the session is already closed".to_owned());
        }
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Exec { command, reply })
            .map_err(|_| "the connection is gone".to_owned())?;
        Ok(answer)
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Everything one attempt reports to and takes commands from.
///
/// They travel as one value because they are created together and all belong to the same
/// connection: the terminal's commands, the answers to the identity question, the two
/// subsystem wirings, and the channel a browser or a transfer opens its own channel
/// through.
struct Channels {
    commands: UnboundedReceiver<Command>,
    events: crate::output::Sender<RemoteEvent>,
    decisions: UnboundedReceiver<TrustAnswer>,
    challenge: Arc<ChallengeSlot>,
    challenge_cancel: crate::transport::Cancel,
    cancelled: UnboundedReceiver<()>,
    files: sftp::Wiring,
    transfers: transfer::Wiring,
    forwards: tokio::sync::mpsc::UnboundedSender<forwarding::ForwardEvent>,
    gate: std::sync::Arc<forwarding::ForwardGate>,
    /// This session's X11 forwarding, shared with the handler.
    x11: Arc<X11Gate>,
    x11_events: tokio::sync::mpsc::UnboundedReceiver<X11Notice>,
    /// This session's SSH agent forwarding gate, shared with the handler.
    agent_forward: Arc<AgentForwardGate>,
    agent_forward_events: tokio::sync::mpsc::UnboundedReceiver<AgentForwardStatus>,
    open: UnboundedSender<Command>,
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
    active_extra_shells: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    primary_released: Arc<AtomicBool>,
    transport_weak: Weak<SharedTransportInner>,
}

/// Returns `true` while at least one sibling shell or non-primary [`SharedSshTransport`]
/// holder still owns this transport.
///
/// Reads `strong_count()` before `primary_released` to pair with `mark_primary_released()`
/// (`SeqCst` store) preceding the primary handle's drop, avoiding any temporary `Weak::upgrade`
/// on the worker thread that could race with `Arc::try_unwrap` or run `Drop` on the worker.
pub(crate) fn has_remaining_transport_holders(
    transport_weak: &Weak<SharedTransportInner>,
    primary_released: &AtomicBool,
    active_extra_shells: &AtomicUsize,
) -> bool {
    if active_extra_shells.load(Ordering::SeqCst) > 0 {
        return true;
    }
    let strong = transport_weak.strong_count();
    let expected_primary = usize::from(!primary_released.load(Ordering::SeqCst));
    strong > expected_primary
}

/// Runs one attempt to completion, reporting everything through the event channel.
async fn run(request: ConnectRequest, channels: Channels) {
    let events = channels.events.clone();
    let gate = Arc::clone(&channels.x11);
    let agent_gate = Arc::clone(&channels.agent_forward);
    let result = connect_and_shell(request, channels).await;
    // Whatever ended the session, no bridge may stay open: closing stops accepting
    // new display or agent channels before the open ones are dropped.
    gate.close();
    agent_gate.close();
    if let Err(error) = result {
        let _ = events.send(RemoteEvent::Failed(error));
    }
}

async fn connect_and_shell(
    request: ConnectRequest,
    channels: Channels,
) -> Result<(), ConnectError> {
    let Channels {
        mut commands,
        events,
        decisions,
        challenge,
        challenge_cancel,
        cancelled,
        files,
        transfers,
        forwards: forward_events,
        gate,
        x11: x11_gate,
        mut x11_events,
        agent_forward: agent_forward_gate,
        mut agent_forward_events,
        open: open_commands,
        negotiated,
        active_extra_shells,
        alive,
        primary_released,
        transport_weak,
    } = channels;
    let target = request.target();
    let open_shell = request.open_shell;
    let request_probe = request.probe_platform;
    let x11_mode = request.x11;
    let forward_agent = request.forward_agent;
    let challenge_timeout = request.auth_challenge_timeout;
    let security_profile = request.security_profile;
    let known_keys = request.effective_known_keys();
    let material = Material::resolve(request.auth).await?;

    let config = Arc::new(security::client_config_with_profile(
        &request.policy,
        security_profile,
    ));
    let recorded = Arc::new(Mutex::new(None::<ConnectError>));
    let progress = Arc::new(HandshakeProgress::default());
    let shell_requests = ShellRequestQueue::new();
    let mut carrier_lost = gate.subscribe_lost();
    let handler = ClientHandler {
        host: request.host.clone(),
        port: request.port,
        hop_label: target.clone(),
        known: known_keys,
        events: events.clone(),
        decisions,
        cancelled,
        progress: Arc::clone(&progress),
        recorded: Arc::clone(&recorded),
        gate: Arc::clone(&gate),
        x11: Arc::clone(&x11_gate),
        agent_forward: Arc::clone(&agent_forward_gate),
        shell_requests: Arc::clone(&shell_requests),
        negotiated: Arc::clone(&negotiated),
    };

    let mut handle = match dial(
        config,
        (request.host.as_str(), request.port),
        handler,
        &progress,
        request.policy.connect_timeout(),
    )
    .await
    {
        Ok(handle) => handle,
        Err(DialFailure::Timeout) => return Err(ConnectError::TimedOut { target }),
        Err(DialFailure::Attempt(error)) => {
            // The handler knows more than the transport error does: it saw the
            // identity that was refused, that changed, or that was never decided on,
            // so its verdict wins over the transport's own wording.
            let recorded = recorded.lock().ok().and_then(|slot| slot.clone());
            if let Some(recorded) = recorded {
                return Err(recorded);
            }
            if security_profile == SshSecurityProfile::StrictPostQuantum
                && security::is_strict_pq_negotiation_failure(&error)
            {
                return Err(ConnectError::StrictPostQuantumRequired {
                    reason: error.to_string(),
                });
            }
            return Err(error);
        }
    };

    let challenge_events = events.clone();
    let challenge_ctx = ChallengeContext {
        slot: challenge,
        host_id: None,
        emit: Box::new(move |asked| {
            challenge_events
                .send(RemoteEvent::AuthChallenge(asked))
                .is_ok()
        }),
        cancel: challenge_cancel,
        timeout: challenge_timeout,
    };
    let auth_method_label =
        authenticate(&mut handle, &request.user, material, &challenge_ctx).await?;
    if let Ok(mut list) = negotiated.lock()
        && let Some(entry) = list.last_mut()
    {
        entry.auth_method = Some(auth_method_label);
    }
    let handle = Arc::new(handle);

    let mut primary_channel_num: Option<u32> = None;
    let shell = if open_shell {
        // Prepare local X11 and SSH agent prerequisites before opening the shell
        // channel so any local error is reported cleanly without stopping the shell.
        if !x11_mode.is_enabled() {
            let _ = events.send(RemoteEvent::X11(X11Status::Off));
        }
        let prepared = if x11_mode.is_enabled() {
            match x11::arm(x11_mode).await {
                Ok(prepared) => Some(prepared),
                Err(failure) => {
                    let _ = events.send(RemoteEvent::X11(X11Status::Failed {
                        reason: failure.to_string(),
                        next_step: failure.next_step(),
                    }));
                    None
                }
            }
        } else {
            None
        };

        let mut agent_ready_to_request = false;
        if !forward_agent {
            let _ = events.send(RemoteEvent::AgentForward(AgentForwardStatus::Off));
        } else {
            match agent::prepare_forward(agent_forward_gate.kind()).await {
                Ok(()) => agent_ready_to_request = true,
                Err(error) => {
                    agent_forward_gate.fail(
                        error.to_string(),
                        format!(
                            "{} The SSH session itself is not affected.",
                            error.next_step()
                        ),
                    );
                }
            }
        }

        let channel =
            handle
                .channel_open_session()
                .await
                .map_err(|error| ConnectError::PtyRejected {
                    reason: error.to_string(),
                })?;
        let channel_num = channel.id().number();
        primary_channel_num = Some(channel_num);
        shell_requests.begin_shell(channel_num);
        x11_gate.shell_requests(channel_num, prepared.is_some());

        let size = request.size.clamped();
        shell_requests.push(channel_num, ShellRequest::Pty);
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
            .map_err(|error| ConnectError::PtyRejected {
                reason: error.to_string(),
            })?;

        if let Some(prepared) = prepared {
            shell_requests.push(channel_num, ShellRequest::X11);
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
                    x11_gate.announce(&prepared);
                }
                Err(error) => {
                    let failure = x11::X11Failure::Lost {
                        detail: error.to_string(),
                    };
                    let _ = events.send(RemoteEvent::X11(X11Status::Failed {
                        reason: failure.to_string(),
                        next_step: failure.next_step(),
                    }));
                }
            }
        }

        if agent_ready_to_request && agent_forward_gate.arm() {
            shell_requests.push(channel_num, ShellRequest::AgentForward);
            if let Err(error) = channel.agent_forward(true).await {
                agent_forward_gate.fail(
                    error.to_string(),
                    "The SSH session itself is not affected.".to_owned(),
                );
            }
        }

        shell_requests.push(channel_num, ShellRequest::Shell);
        channel
            .request_shell(true)
            .await
            .map_err(|error| ConnectError::PtyRejected {
                reason: error.to_string(),
            })?;
        Some(channel.split())
    } else {
        let _ = events.send(RemoteEvent::AgentForward(AgentForwardStatus::Off));
        None
    };

    let _ = events.send(RemoteEvent::Connected);
    // Which system the server runs, asked on a channel of its own once the shell is
    // up, so the question never reaches the terminal and never delays it.
    if request_probe && shell.is_some() {
        let (open, events) = (open_commands.clone(), events.clone());
        tokio::spawn(async move {
            if let Some(platform) = crate::platform::probe(open).await {
                let _ = events.send(RemoteEvent::Platform(platform.to_owned()));
            }
        });
    }

    // The file browser works on this same authenticated connection: its task asks
    // the loop below for an SFTP channel and then runs on its own, so reading a
    // directory never stops the terminal from reading or writing. A pure forward
    // keeps the same path and simply never opens a shell channel.
    tokio::spawn(sftp::serve(files, open_commands.clone()));
    tokio::spawn(transfer::serve(transfers, open_commands.clone()));
    let mut forwards =
        forwarding::ForwardLoop::new(forward_events, Arc::clone(&gate), open_commands);

    if let Some((mut read_half, write_half)) = shell {
        let write_half = Arc::new(write_half);
        let (input, mut input_task) = crate::input::writer(write_half.clone());
        let mut exit_code: Option<u32> = None;
        let mut x11_open = true;
        let mut agent_open = true;
        let has_other_holders = || {
            has_remaining_transport_holders(
                &transport_weak,
                &primary_released,
                &active_extra_shells,
            )
        };
        loop {
            tokio::select! {
                biased;
                changed = carrier_lost.changed() => {
                    if changed.is_err() || carrier_lost.borrow().is_some() {
                        alive.store(false, Ordering::SeqCst);
                        forwards.shutdown(&handle).await;
                        return Err(ConnectError::Disconnected {
                            reason: disconnect_detail(&carrier_lost),
                        });
                    }
                }
                result = &mut input_task => {
                    let reason = match result { Ok(Err(reason)) => reason, _ => "the SSH input worker stopped".to_owned() };
                    let _ = write_half.eof().await;
                    let _ = write_half.close().await;
                    if let Some(num) = primary_channel_num.take() {
                        shell_requests.finish_channel(num);
                    }
                    if carrier_lost.borrow().is_none() && has_other_holders() {
                        let _ = events.send(RemoteEvent::Failed(ConnectError::Disconnected { reason }));
                        break;
                    }
                    alive.store(false, Ordering::SeqCst);
                    forwards.shutdown(&handle).await;
                    return Err(ConnectError::Disconnected { reason });
                }
                status = agent_forward_events.recv(), if agent_open => {
                    match status {
                        Some(status) => {
                            if events.send(RemoteEvent::AgentForward(status)).is_err() {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(&handle).await;
                                return Ok(());
                            }
                        }
                        None => agent_open = false,
                    }
                }
                notice = x11_events.recv(), if x11_open => {
                    match notice {
                        Some(X11Notice::Status(status)) => {
                            if events.send(RemoteEvent::X11(status)).is_err() {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(&handle).await;
                                return Ok(());
                            }
                        }
                        // A refusal is answered with what the server says about its own
                        // xauth, which is the only way the two server-side causes can be
                        // told apart. The answer is best effort and never blocks the
                        // session for long.
                        Some(X11Notice::Refused) => {
                            let status = x11::refusal_status(&handle).await;
                            if events.send(RemoteEvent::X11(status)).is_err() {
                                let _ = write_half.eof().await;
                                let _ = write_half.close().await;
                                if let Some(num) = primary_channel_num.take() {
                                    shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    break;
                                }
                                forwards.shutdown(&handle).await;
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
                            shell_requests.finish_channel(num);
                        }
                        forwards.shutdown(&handle).await;
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(());
                    };
                    let Some(command) = forwards.accept_command(&handle, command).await else {
                        continue;
                    };
                    match command {
                        Command::ClosePrimaryShell => {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                shell_requests.finish_channel(num);
                            }
                            if has_other_holders() {
                                break;
                            }
                            forwards.shutdown(&handle).await;
                            let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                            return Ok(());
                        }
                        Command::Close => {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                shell_requests.finish_channel(num);
                            }
                            forwards.shutdown(&handle).await;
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
                                Arc::clone(&handle),
                                Arc::clone(&shell_requests),
                                Arc::clone(&active_extra_shells),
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
                                    shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    let _ = events.send(RemoteEvent::Failed(
                                        ConnectError::Disconnected {
                                            reason: error.to_string(),
                                        },
                                    ));
                                    break;
                                }
                                forwards.shutdown(&handle).await;
                                return Err(ConnectError::Disconnected {
                                    reason: error.to_string(),
                                });
                            }
                        }
                        Command::Sftp(reply) => {
                            // One round trip, inside the loop: the channel has to be opened
                            // where the connection handle is, and this is the only owner.
                            let _ = reply.send(open_sftp_channel(&handle).await);
                        }
                        Command::Exec { command, reply } => {
                            let handle = Arc::clone(&handle);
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
                                    shell_requests.finish_channel(num);
                                }
                                if carrier_lost.borrow().is_none() && has_other_holders() {
                                    let _ = events.send(RemoteEvent::Failed(
                                        ConnectError::Disconnected {
                                            reason: error.to_string(),
                                        },
                                    ));
                                    break;
                                }
                                forwards.shutdown(&handle).await;
                                return Err(ConnectError::Disconnected {
                                    reason: error.to_string(),
                                });
                            }
                        }
                        Command::Forward(_) | Command::DirectTcp { .. } | Command::OpenStream { .. } => {}
                    }
                }
                message = read_half.wait() => match message {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        // A terminal shows stderr and stdout in one grid, so both arrive
                        // as output; the distinction the protocol makes is not one the
                        // pane can draw.
                        if events.data(&data, RemoteEvent::Data).await.is_err() {
                            let _ = write_half.eof().await;
                            let _ = write_half.close().await;
                            if let Some(num) = primary_channel_num.take() {
                                shell_requests.finish_channel(num);
                            }
                            if carrier_lost.borrow().is_none() && has_other_holders() {
                                break;
                            }
                            forwards.shutdown(&handle).await;
                            return Ok(());
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    // EOF closes only the server's output, not the channel. The exit
                    // status may arrive afterwards (RFC 4254, sections 5.3 and 6.10).
                    Some(ChannelMsg::Eof) => {}
                    Some(ChannelMsg::Close) | None => {
                        let _ = events.send(RemoteEvent::Exited { code: exit_code });
                        if let Some(num) = primary_channel_num.take() {
                            shell_requests.finish_channel(num);
                        }
                        if carrier_lost.borrow().is_none() && has_other_holders() {
                            break;
                        }
                        forwards.shutdown(&handle).await;
                        let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                        return Ok(());
                    }
                    Some(_) => {}
                },
            }
        }
    }

    loop {
        tokio::select! {
            biased;
            changed = carrier_lost.changed() => {
                if changed.is_err() || carrier_lost.borrow().is_some() {
                    alive.store(false, Ordering::SeqCst);
                    forwards.shutdown(&handle).await;
                    return Err(ConnectError::Disconnected {
                        reason: disconnect_detail(&carrier_lost),
                    });
                }
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    forwards.shutdown(&handle).await;
                    let _ = handle.disconnect(Disconnect::ByApplication, "", "").await;
                    return Ok(());
                };
                let Some(command) = forwards.accept_command(&handle, command).await else {
                    continue;
                };
                match command {
                    Command::Close => {
                        forwards.shutdown(&handle).await;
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
                            Arc::clone(&handle),
                            Arc::clone(&shell_requests),
                            Arc::clone(&active_extra_shells),
                            gate.subscribe_lost(),
                            size,
                            term,
                            shell_cmds,
                            shell_events,
                        );
                    }
                    Command::Sftp(reply) => {
                        let _ = reply.send(open_sftp_channel(&handle).await);
                    }
                    Command::Exec { command, reply } => {
                        let handle = Arc::clone(&handle);
                        tokio::spawn(async move {
                            let result = open_exec_channel(&handle, &command).await;
                            if let Err(Ok(channel)) = reply.send(result) {
                                let _ = channel.eof().await;
                                let _ = channel.close().await;
                            }
                        });
                    }
                    // No primary shell is open in this multiplexed/forward-only loop.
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

/// Opens an SFTP subsystem channel on the live connection.
///
/// A server without an SFTP subsystem answers the subsystem request with a failure.
/// That is a statement about the server's configuration and not about the shell, so
/// it is reported as its own kind of failure: the terminal keeps running, and the
/// file view says the server has no SFTP instead of claiming the session ended.
pub(crate) async fn open_sftp_channel<H: client::Handler>(
    handle: &client::Handle<H>,
) -> Result<Channel<client::Msg>, ChannelFailure> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| ChannelFailure::Lost {
            reason: error.to_string(),
        })?;
    channel
        .request_subsystem(true, sftp::SFTP_SUBSYSTEM)
        .await
        .map_err(|error| match error {
            russh::Error::RequestDenied => ChannelFailure::Unavailable {
                reason: "the server refused the sftp subsystem".to_owned(),
            },
            other => ChannelFailure::Lost {
                reason: other.to_string(),
            },
        })?;
    Ok(channel)
}

/// Opens a session channel and asks the server to run one command on it.
///
/// This is what the traditional SCP copy needs: the server runs its own copy program,
/// and the channel is the pipe that program speaks its control records on. The text is
/// the caller's, already quoted; a server that refuses the request answers on the
/// channel itself, which is why an accepted request is not the same as a started
/// program.
pub(crate) async fn open_exec_channel<H: client::Handler>(
    handle: &client::Handle<H>,
    command: &str,
) -> Result<Channel<client::Msg>, ChannelFailure> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| match error {
            russh::Error::ChannelOpenFailure(_) | russh::Error::RequestDenied => {
                ChannelFailure::Unavailable {
                    reason: error.to_string(),
                }
            }
            other => ChannelFailure::Lost {
                reason: other.to_string(),
            },
        })?;
    channel
        .exec(true, command)
        .await
        .map_err(|error| match error {
            russh::Error::RequestDenied => ChannelFailure::Unavailable {
                reason: "the server refused the exec request".to_owned(),
            },
            other => ChannelFailure::Lost {
                reason: other.to_string(),
            },
        })?;
    Ok(channel)
}

/// Why a dial stopped before it produced a connected handle.
pub(crate) enum DialFailure {
    /// The machine part of the handshake did not finish before the deadline.
    Timeout,
    /// The attempt ended with an error, which the handler may describe better.
    Attempt(ConnectError),
}

/// Runs the handshake, but only the machine part of it under a deadline.
///
/// The deadline covers the dial and the key exchange, which is work nobody has to
/// think about. It stops the moment the handler says the user is being asked about an
/// unknown identity, and it never comes back: comparing a fingerprint and deciding
/// what to do about it is the user's work, and a session that is still waiting for
/// that answer is reported as undecided rather than as a slow server.
async fn dial<A: tokio::net::ToSocketAddrs>(
    config: Arc<client::Config>,
    addrs: A,
    handler: ClientHandler,
    progress: &HandshakeProgress,
    timeout: Duration,
) -> Result<client::Handle<ClientHandler>, DialFailure> {
    finish_dial(client::connect(config, addrs, handler), progress, timeout).await
}

/// Runs a handshake future with the same deadline rules as a direct TCP dial.
///
/// The chain uses this for a stream that is already open — a jump channel or a
/// confirmed ProxyCommand — so the deadline still stops when the user is asked
/// about an identity and still does not apply to that decision.
pub(crate) async fn finish_dial<H, F>(
    connecting: F,
    progress: &HandshakeProgress,
    timeout: Duration,
) -> Result<client::Handle<H>, DialFailure>
where
    H: client::Handler,
    F: std::future::Future<Output = Result<client::Handle<H>, ConnectError>>,
{
    let mut connecting = Box::pin(connecting);
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        match progress.stage() {
            // From here on the attempt is either waiting for the user or carrying out
            // what the user decided; both finish without a deadline.
            HandshakeStage::WaitingForUser | HandshakeStage::UserDecided => {
                return connecting.as_mut().await.map_err(DialFailure::Attempt);
            }
            HandshakeStage::Machine => {}
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        tokio::select! {
            result = connecting.as_mut() => return result.map_err(DialFailure::Attempt),
            () = tokio::time::sleep(remaining) => {
                // The question may have reached the user during the very poll that was
                // running when the deadline passed; if it did, the wait is theirs.
                if progress.stage() == HandshakeStage::Machine {
                    return Err(DialFailure::Timeout);
                }
            }
        }
    }
}

/// The credentials of one attempt, resolved before the handshake starts.
pub(crate) enum Material {
    Password(shellune_core::SecretString),
    Key(Arc<russh::keys::PrivateKey>),
    Agent {
        kind: AgentKind,
        client: agent::DynamicAgent,
    },
    /// What the automatic method found on this computer, in the order it is tried:
    /// host-configured managed keys -> host-configured identity files -> SSH Agent
    /// -> default `~/.ssh/id_*` keys -> remembered/provided password -> keyboard-interactive.
    Auto {
        priority_keys: Vec<Arc<russh::keys::PrivateKey>>,
        agent: Option<agent::DynamicAgent>,
        keys: Vec<Arc<russh::keys::PrivateKey>>,
        password: Option<shellune_core::SecretString>,
    },
}

impl Material {
    pub(crate) async fn resolve(auth: AuthMethod) -> Result<Self, ConnectError> {
        match auth {
            AuthMethod::Password { password } => Ok(Self::Password(password)),
            AuthMethod::KeyFile { path, passphrase } => {
                let key = load_private_key(&path, passphrase.as_ref())?;
                Ok(Self::Key(Arc::new(key)))
            }
            AuthMethod::Agent { kind } => {
                let client = agent::connect(kind).await?;
                Ok(Self::Agent { kind, client })
            }
            // A managed key arrives as a one-time PEM from the unlocked vault and
            // is parsed right here, in memory: no temporary file is written and
            // none is needed, because the parsed key is the very type this
            // transport signs with.
            AuthMethod::ManagedKey { private_key } => {
                let key =
                    keys::import_private_key(&private_key, None).map_err(managed_key_error)?;
                Ok(Self::Key(Arc::new(key)))
            }
            AuthMethod::Auto {
                managed_keys,
                preferred_keys,
                agent: kind,
                keys,
                password,
            } => {
                // Whatever is not there is skipped, not reported: an agent that is not
                // running or a key that needs a passphrase is simply not one of the
                // things this attempt can offer.
                let mut priority_keys: Vec<Arc<russh::keys::PrivateKey>> = managed_keys
                    .iter()
                    .filter_map(|pem| keys::import_private_key(pem, None).ok())
                    .map(Arc::new)
                    .collect();
                priority_keys.extend(
                    preferred_keys
                        .iter()
                        .filter_map(|path| load_private_key(path, None).ok())
                        .map(Arc::new),
                );
                let agent = match kind {
                    Some(kind) => agent::connect(kind).await.ok(),
                    None => None,
                };
                let keys = keys
                    .iter()
                    .filter_map(|path| load_private_key(path, None).ok())
                    .map(Arc::new)
                    .collect();
                Ok(Self::Auto {
                    priority_keys,
                    agent,
                    keys,
                    password,
                })
            }
        }
    }
}

/// What a managed key's refusal is called in the session's own vocabulary.
///
/// A managed key has no path, so the key errors carry a label instead - and the
/// label names where the key lives rather than a file that does not exist.
fn managed_key_error(error: ManagedKeyError) -> ConnectError {
    match error {
        ManagedKeyError::EncryptedWithoutPassphrase => ConnectError::KeyEncrypted {
            path: MANAGED_KEY_LABEL.to_owned(),
        },
        ManagedKeyError::PassphraseRejected => ConnectError::KeyDecryptFailed {
            path: MANAGED_KEY_LABEL.to_owned(),
        },
        // The remaining refusals are about the text itself; the reasons come
        // from the parser and never contain key material.
        other => ConnectError::KeyInvalid {
            path: MANAGED_KEY_LABEL.to_owned(),
            reason: other.to_string(),
        },
    }
}

/// Stands in the path field of a key error for a key that has no file.
const MANAGED_KEY_LABEL: &str = "<application key>";

/// Authenticates with one in-memory private key, automatically routing standard
/// composite post-quantum keys (`ssh-mldsa44-ed25519`, `ssh-mldsa87-p384`) through
/// [`CompositeSigner`] + `authenticate_publickey_with` (R1).
async fn authenticate_private_key<H: client::Handler>(
    handle: &mut client::Handle<H>,
    user: &str,
    key: Arc<russh::keys::PrivateKey>,
) -> Result<(AuthResult, String), ConnectError> {
    if let Some(composite_alg) = pqc::composite_algorithm_of_private(&key) {
        let mut signer =
            CompositeSigner::new(Arc::clone(&key)).map_err(|error| ConnectError::KeyInvalid {
                path: MANAGED_KEY_LABEL.to_owned(),
                reason: error.to_string(),
            })?;
        let public = signer.public_key();
        let result = handle
            .authenticate_publickey_with(user, public, None, &mut signer)
            .await
            .map_err(|error| ConnectError::Unreachable {
                reason: error.to_string(),
            })?;
        return Ok((result, format!("publickey ({composite_alg})")));
    }
    let alg_label = key.algorithm().to_string();
    let hash_alg = rsa_hash_alg(handle, &key).await;
    let result = handle
        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, hash_alg))
        .await
        .map_err(ConnectError::from)?;
    Ok((result, format!("publickey ({alg_label})")))
}

/// Tries the authentication method(s) chosen for this attempt, including composite PQ
/// publickey auth, `keyboard-interactive`, and `partial_success` multi-step flows (R1).
///
/// Returns a redacted authentication method label on success (never containing secrets).
pub(crate) async fn authenticate<H: client::Handler>(
    handle: &mut client::Handle<H>,
    user: &str,
    material: Material,
    challenge: &ChallengeContext,
) -> Result<String, ConnectError> {
    match material {
        Material::Password(password) => {
            let result = handle
                .authenticate_password(user, password.expose())
                .await
                .map_err(ConnectError::from)?;
            match result {
                AuthResult::Success => Ok("password".to_owned()),
                AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                } => {
                    let kbd_offered = remaining_methods.contains(&MethodKind::KeyboardInteractive);
                    let password_still_allowed = remaining_methods.contains(&MethodKind::Password);
                    if kbd_offered && (partial_success || !password_still_allowed) {
                        finish_keyboard_interactive(handle, user, challenge).await?;
                        Ok(if partial_success {
                            "password + keyboard-interactive".to_owned()
                        } else {
                            "keyboard-interactive".to_owned()
                        })
                    } else {
                        Err(ConnectError::AuthRejected)
                    }
                }
            }
        }
        Material::Key(key) => {
            let pq_alg = pqc::composite_algorithm_of_private(&key);
            let (result, method_label) = authenticate_private_key(handle, user, key).await?;
            match result {
                AuthResult::Success => Ok(method_label),
                AuthResult::Failure {
                    remaining_methods,
                    partial_success: true,
                } if remaining_methods.contains(&MethodKind::KeyboardInteractive) => {
                    finish_keyboard_interactive(handle, user, challenge).await?;
                    Ok(format!("{method_label} + keyboard-interactive"))
                }
                AuthResult::Failure { .. } => {
                    if let Some(alg) = pq_alg {
                        Err(ConnectError::PostQuantumKeyRejected {
                            algorithm: alg.as_str().to_owned(),
                        })
                    } else {
                        Err(ConnectError::AuthRejected)
                    }
                }
            }
        }
        Material::Agent { kind, mut client } => {
            let identities = client.request_identities().await.map_err(|error| {
                ConnectError::AgentUnavailable {
                    agent: kind,
                    reason: error.to_string(),
                }
            })?;
            if identities.is_empty() {
                return Err(ConnectError::AgentHasNoIdentity { agent: kind });
            }
            for identity in identities {
                let public = identity.public_key().into_owned();
                let alg_label = public.algorithm().to_string();
                let hash_alg = rsa_hash_alg_for_public(handle, &public).await;
                match handle
                    .authenticate_publickey_with(user, public, hash_alg, &mut client)
                    .await
                {
                    Ok(AuthResult::Success) => return Ok(format!("agent ({alg_label})")),
                    Ok(AuthResult::Failure {
                        remaining_methods,
                        partial_success: true,
                    }) => {
                        if remaining_methods.contains(&MethodKind::KeyboardInteractive) {
                            finish_keyboard_interactive(handle, user, challenge).await?;
                            return Ok(format!("agent ({alg_label}) + keyboard-interactive"));
                        }
                        return Err(ConnectError::AuthRejected);
                    }
                    Ok(AuthResult::Failure { .. }) => {}
                    Err(error) => {
                        return Err(ConnectError::AgentSignFailed {
                            agent: kind,
                            reason: error.to_string(),
                        });
                    }
                }
            }
            Err(ConnectError::AgentIdentityRejected { agent: kind })
        }
        Material::Auto {
            priority_keys,
            agent,
            keys,
            password,
        } => {
            let mut partial_done = false;
            let mut partial_label: Option<String> = None;
            let mut last_remaining: Option<MethodSet> = None;

            // 1 & 2. Host-configured managed keys, then host-configured identity files.
            for key in priority_keys {
                let (result, method_label) = authenticate_private_key(handle, user, key).await?;
                match result {
                    AuthResult::Success => return Ok(method_label),
                    AuthResult::Failure {
                        remaining_methods,
                        partial_success: true,
                    } => {
                        partial_done = true;
                        partial_label = Some(method_label);
                        last_remaining = Some(remaining_methods);
                        break;
                    }
                    AuthResult::Failure {
                        remaining_methods,
                        partial_success: false,
                    } => {
                        last_remaining = Some(remaining_methods);
                    }
                }
            }

            // 3. System SSH agent identities.
            if !partial_done
                && let Some(mut client) = agent
                && let Ok(identities) = client.request_identities().await
            {
                for identity in identities {
                    let public = identity.public_key().into_owned();
                    let alg_label = public.algorithm().to_string();
                    let hash_alg = rsa_hash_alg_for_public(handle, &public).await;
                    if let Ok(result) = handle
                        .authenticate_publickey_with(user, public, hash_alg, &mut client)
                        .await
                    {
                        match result {
                            AuthResult::Success => return Ok(format!("agent ({alg_label})")),
                            AuthResult::Failure {
                                remaining_methods,
                                partial_success: true,
                            } => {
                                partial_done = true;
                                partial_label = Some(format!("agent ({alg_label})"));
                                last_remaining = Some(remaining_methods);
                                break;
                            }
                            AuthResult::Failure {
                                remaining_methods,
                                partial_success: false,
                            } => {
                                last_remaining = Some(remaining_methods);
                            }
                        }
                    }
                }
            }

            // 4. Default ~/.ssh/id_* keys.
            if !partial_done {
                for key in keys {
                    let (result, method_label) =
                        authenticate_private_key(handle, user, key).await?;
                    match result {
                        AuthResult::Success => return Ok(method_label),
                        AuthResult::Failure {
                            remaining_methods,
                            partial_success: true,
                        } => {
                            partial_done = true;
                            partial_label = Some(method_label);
                            last_remaining = Some(remaining_methods);
                            break;
                        }
                        AuthResult::Failure {
                            remaining_methods,
                            partial_success: false,
                        } => {
                            last_remaining = Some(remaining_methods);
                        }
                    }
                }
            }

            // 5. Remembered or provided password fallback.
            let had_password = password.is_some();
            if let Some(password) = password {
                let password_allowed = last_remaining
                    .as_ref()
                    .is_none_or(|methods| methods.contains(&MethodKind::Password));
                if password_allowed {
                    let result = handle
                        .authenticate_password(user, password.expose())
                        .await
                        .map_err(ConnectError::from)?;
                    match result {
                        AuthResult::Success => {
                            return Ok(match partial_label {
                                Some(first) => format!("{first} + password"),
                                None => "password".to_owned(),
                            });
                        }
                        AuthResult::Failure {
                            remaining_methods,
                            partial_success,
                        } => {
                            if partial_success {
                                partial_done = true;
                                partial_label = Some("password".to_owned());
                            }
                            last_remaining = Some(remaining_methods);
                        }
                    }
                }
            }
            if last_remaining.is_none() {
                let probed = handle
                    .authenticate_none(user)
                    .await
                    .map_err(ConnectError::from)?;
                match probed {
                    AuthResult::Success => return Ok("none".to_owned()),
                    AuthResult::Failure {
                        remaining_methods,
                        partial_success,
                    } => {
                        if partial_success {
                            partial_done = true;
                        }
                        last_remaining = Some(remaining_methods);
                    }
                }
            }

            // 6. keyboard-interactive fallback / second factor.
            if let Some(remaining) = last_remaining
                && remaining.contains(&MethodKind::KeyboardInteractive)
                && (partial_done || !had_password || !remaining.contains(&MethodKind::Password))
            {
                finish_keyboard_interactive(handle, user, challenge).await?;
                return Ok(match partial_label {
                    Some(first) => format!("{first} + keyboard-interactive"),
                    None => "keyboard-interactive".to_owned(),
                });
            }
            Err(ConnectError::AuthRejected)
        }
    }
}

/// Runs one or more `keyboard-interactive` exchanges (including consecutive `partial_success`
/// keyboard-interactive steps) until the server accepts, rejects, or the user cancels/times out.
async fn finish_keyboard_interactive<H: client::Handler>(
    handle: &mut client::Handle<H>,
    user: &str,
    challenge: &ChallengeContext,
) -> Result<(), ConnectError> {
    let mut attempts = 0usize;
    loop {
        attempts += 1;
        if attempts > MAX_CHALLENGE_ROUNDS {
            return Err(ConnectError::AuthRejected);
        }
        match run_keyboard_interactive(handle, user, challenge).await? {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods,
                partial_success: true,
            } if remaining_methods.contains(&MethodKind::KeyboardInteractive) => continue,
            AuthResult::Failure { .. } => return Err(ConnectError::AuthRejected),
        }
    }
}

async fn run_keyboard_interactive<H: client::Handler>(
    handle: &mut client::Handle<H>,
    user: &str,
    challenge: &ChallengeContext,
) -> Result<AuthResult, ConnectError> {
    let mut reply = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
        .map_err(ConnectError::from)?;
    for _ in 0..MAX_CHALLENGE_ROUNDS {
        match reply {
            KeyboardInteractiveAuthResponse::Success => return Ok(AuthResult::Success),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods,
                partial_success,
            } => {
                return Ok(AuthResult::Failure {
                    remaining_methods,
                    partial_success,
                });
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                // RFC 4256 section 3.3: an InfoRequest with zero prompts must still be
                // answered with zero responses without blocking for user input.
                if prompts.is_empty() {
                    reply = handle
                        .authenticate_keyboard_interactive_respond(Vec::new())
                        .await
                        .map_err(ConnectError::from)?;
                    continue;
                }
                let prompt_count = prompts.len();
                let event = AuthChallenge {
                    name: sanitize_challenge_text(&name, 256),
                    instructions: sanitize_challenge_text(&instructions, 1024),
                    prompts: prompts
                        .into_iter()
                        .map(|item| AuthChallengePrompt {
                            prompt: sanitize_challenge_text(&item.prompt, 256),
                            echo: item.echo,
                        })
                        .collect(),
                };
                let receiver = challenge.slot.install(challenge.host_id);
                if !(challenge.emit)(event) {
                    challenge.slot.clear_if(challenge.host_id);
                    return Err(ConnectError::AuthChallengeCancelled);
                }
                let outcome = tokio::select! {
                    answer = receiver => match answer {
                        Ok(Some(responses)) => Ok(responses),
                        Ok(None) | Err(_) => Err(ConnectError::AuthChallengeCancelled),
                    },
                    _ = challenge.cancel.cancelled() => Err(ConnectError::AuthChallengeCancelled),
                    _ = tokio::time::sleep(challenge.timeout) => Err(ConnectError::AuthChallengeTimedOut),
                };
                challenge.slot.clear_if(challenge.host_id);
                let responses = outcome?;
                let mut wire_responses = Vec::with_capacity(prompt_count);
                for index in 0..prompt_count {
                    let value = responses
                        .get(index)
                        .map(|secret| secret.expose().to_owned())
                        .unwrap_or_default();
                    wire_responses.push(value);
                }
                drop(responses);
                reply = handle
                    .authenticate_keyboard_interactive_respond(wire_responses)
                    .await
                    .map_err(ConnectError::from)?;
            }
        }
    }
    Err(ConnectError::AuthRejected)
}

/// The RSA hash algorithm the server supports for a public key, or `None` for non-RSA keys.
async fn rsa_hash_alg_for_public<H: client::Handler>(
    handle: &client::Handle<H>,
    key: &russh::keys::PublicKey,
) -> Option<HashAlg> {
    if !matches!(key.algorithm(), russh::keys::Algorithm::Rsa { .. }) {
        return None;
    }
    match handle.best_supported_rsa_hash().await {
        Ok(Some(Some(hash_alg))) => Some(hash_alg),
        _ => None,
    }
}

/// The RSA hash algorithm the server supports, which is None for other key types.
async fn rsa_hash_alg<H: client::Handler>(
    handle: &client::Handle<H>,
    key: &russh::keys::PrivateKey,
) -> Option<HashAlg> {
    rsa_hash_alg_for_public(handle, key.public_key()).await
}

/// The client handler: the one place that decides whether a server identity is used.
struct ClientHandler {
    host: String,
    port: u16,
    hop_label: String,
    known: KnownHostKeys,
    events: crate::output::Sender<RemoteEvent>,
    decisions: UnboundedReceiver<TrustAnswer>,
    /// Fires when the caller stopped wanting an answer: the form was closed.
    cancelled: UnboundedReceiver<()>,
    progress: Arc<HandshakeProgress>,
    recorded: Arc<Mutex<Option<ConnectError>>>,
    gate: Arc<forwarding::ForwardGate>,
    /// This session's X11 forwarding: inbound display channels are bridged here.
    x11: Arc<X11Gate>,
    /// This session's SSH agent forwarding gate: disabled sessions reject inbound channels.
    agent_forward: Arc<AgentForwardGate>,
    /// Ordered shell channel request queue so X11 and agent replies never collide.
    shell_requests: Arc<ShellRequestQueue>,
    /// Per-hop negotiated security telemetry populated on `kex_done` (R2).
    negotiated: Arc<Mutex<Vec<NegotiatedSecurity>>>,
}

impl ClientHandler {
    fn record(&self, error: ConnectError) {
        if let Ok(mut slot) = self.recorded.lock() {
            *slot = Some(error);
        }
    }
}

impl client::Handler for ClientHandler {
    type Error = ConnectError;

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        names: &russh::Names,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let entry = NegotiatedSecurity::from_kex_names(self.hop_label.clone(), names);
        if let Ok(mut list) = self.negotiated.lock() {
            if let Some(existing) = list.first_mut() {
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
        // The server identity is now known, so the part of the handshake that can be
        // blamed on the network is over: from here on nothing is timed out.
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
                // Same-algorithm (or legacy single-record) mismatch is strictly blocked.
                self.record(ConnectError::HostKeyChanged {
                    stored: stored_fingerprint,
                    presented,
                });
                Ok(false)
            }
            HostKeyVerdict::Unknown | HostKeyVerdict::AdditionalAlgorithm { .. } => {
                // The user is asked, and the connect deadline stops here: a
                // fingerprint that takes a minute to compare is a decision in
                // progress, not a slow server.
                self.progress.set(HandshakeStage::WaitingForUser);
                let _ = self.events.send(RemoteEvent::HostKeyPrompt(HostKeyPrompt {
                    host: self.host.clone(),
                    port: self.port,
                    presented: presented.clone(),
                }));
                let answer = {
                    // Split borrows: both channels are awaited in the same select.
                    let Self {
                        decisions,
                        cancelled,
                        ..
                    } = self;
                    tokio::select! {
                        answer = decisions.recv() => answer,
                        // The form closed, or the session was dropped: nobody can
                        // answer any more, so the attempt ends as undecided instead
                        // of waiting for an answer that will never come.
                        _ = cancelled.recv() => None,
                    }
                };
                self.progress.set(HandshakeStage::UserDecided);
                match answer {
                    Some(TrustAnswer::Accept) => Ok(true),
                    Some(TrustAnswer::Reject) => {
                        self.record(ConnectError::HostKeyRejected { presented });
                        Ok(false)
                    }
                    None => {
                        self.record(ConnectError::HostKeyUndecided { presented });
                        Ok(false)
                    }
                }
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

    /// A server opened an x11 channel for a program of this session.
    ///
    /// It is bridged to this machine's display, with this machine's cookie; a session
    /// that never asked for forwarding refuses the channel.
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
    /// Always explicitly handled here so russh's default `accept()` is never used:
    /// sessions without explicit `forward_agent` reject with `AdministrativelyProhibited`.
    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<client::Msg>,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.agent_forward.open_inbound(channel, reply).await;
        Ok(())
    }

    /// The server accepted a channel request; the answers arrive in request order.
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

    /// The server refused a channel request, routed by FIFO request order.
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

/// A session whose events are supplied by a test instead of a server.
///
/// The window has two states that a live server cannot be made to produce on
/// demand: a batch where the connection notice and the first output arrive
/// together, and an attempt that is still waiting for the identity question while
/// the user answers it or closes the form. Only the events are scripted — the
/// session type, its channels and everything the window does with them are the real
/// ones, so a test here exercises the same path a connection uses.
#[cfg(feature = "test-support")]
pub struct ScriptedSession {
    session: Option<RemoteSession>,
    events: crate::output::Sender<RemoteEvent>,
    answers: Arc<Mutex<Vec<TrustAnswer>>>,
    challenge: Arc<ChallengeSlot>,
    challenge_answers: Arc<Mutex<Vec<Option<Vec<String>>>>>,
}

#[cfg(feature = "test-support")]
impl ScriptedSession {
    /// A session that has reported nothing yet.
    #[must_use]
    pub fn new() -> Self {
        let (commands, command_rx) = unbounded_channel();
        let (events, event_rx) = crate::output::channel();
        let (decisions, mut decision_rx) = unbounded_channel();
        let (cancelled, cancel_rx) = unbounded_channel();
        let answers = Arc::new(Mutex::new(Vec::new()));
        let challenge = Arc::new(ChallengeSlot::new());
        let challenge_answers = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&answers);
        thread::Builder::new()
            .name("shellune-ssh-scripted".to_owned())
            .spawn(move || {
                // Holding the command side open lets a test type into a scripted
                // pane; what matters here is recording the answers the window gives,
                // so a test can prove a decision really reached the transport.
                let _commands = command_rx;
                let _cancelled = cancel_rx;
                while let Some(answer) = decision_rx.blocking_recv() {
                    if let Ok(mut answers) = recorded.lock() {
                        answers.push(answer);
                    }
                }
            })
            .expect("the scripted session thread can be created");
        Self {
            session: Some(RemoteSession {
                input_budget: Default::default(),
                commands,
                decisions,
                challenge: Arc::clone(&challenge),
                cancelled,
                events: event_rx,
                size: PtySize::default(),
                closed: false,
                // A scripted session has no server, so there is no worker whose
                // goodbye the close could wait for: nothing is dialled, nothing is
                // disconnected, and the close has nothing to confirm.
                transport: None,
                negotiated: Arc::new(Mutex::new(Vec::new())),
                close_notes: Vec::new(),
                // A scripted session has no server, so it has no browsable side and no
                // transfer side: the window's tests supply those answers themselves.
                files: None,
                transfers: None,
                forwards: None,
            }),
            events,
            answers,
            challenge,
            challenge_answers,
        }
    }

    /// Reports an event, exactly as the transport would report it.
    pub fn push(&self, event: RemoteEvent) {
        if matches!(event, RemoteEvent::AuthChallenge(_)) {
            let receiver = self.challenge.install(None);
            let recorded = Arc::clone(&self.challenge_answers);
            thread::Builder::new()
                .name("shellune-ssh-scripted-challenge".to_owned())
                .spawn(move || {
                    if let Ok(answer) = receiver.blocking_recv() {
                        let plain = answer.map(|secrets| {
                            secrets
                                .into_iter()
                                .map(|secret| secret.expose().to_owned())
                                .collect()
                        });
                        if let Ok(mut answers) = recorded.lock() {
                            answers.push(plain);
                        }
                    }
                })
                .expect("scripted challenge recorder thread");
        }
        let _ = self.events.send(event);
    }

    /// The session to hand to a pane or a window. It can be taken once.
    pub fn take_session(&mut self) -> RemoteSession {
        self.session
            .take()
            .expect("a scripted session is taken exactly once")
    }

    /// The answers the window has given so far.
    #[must_use]
    pub fn answers(&self) -> Vec<TrustAnswer> {
        self.answers
            .lock()
            .map(|answers| answers.clone())
            .unwrap_or_default()
    }

    /// The `keyboard-interactive` challenge responses the window has given so far.
    #[must_use]
    pub fn challenge_answers(&self) -> Vec<Option<Vec<String>>> {
        self.challenge_answers
            .lock()
            .map(|answers| answers.clone())
            .unwrap_or_default()
    }
}

#[cfg(feature = "test-support")]
impl Default for ScriptedSession {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_is_what_reaches_the_ssh_library() {
        let defaults = shellune_core::ConnectionDefaults::default();
        let config = client_config(&defaults.policy());
        assert_eq!(
            config.keepalive_interval,
            Some(Duration::from_secs(30)),
            "a host that says nothing probes every 30 seconds"
        );
        assert_eq!(config.keepalive_max, 3);
        assert_eq!(
            config.inactivity_timeout, None,
            "an idle shell that answers is never closed for silence"
        );

        let own = shellune_core::HostConnection::new(Some(90), Some(6), Some(9)).expect("valid");
        let config = client_config(&defaults.policy_for(Some(own)));
        assert_eq!(config.keepalive_interval, Some(Duration::from_secs(90)));
        assert_eq!(config.keepalive_max, 6);
        assert_eq!(config.inactivity_timeout, None);

        let off = defaults.policy_for(Some(shellune_core::HostConnection::keepalive_off()));
        let config = client_config(&off);
        assert_eq!(
            config.keepalive_interval, None,
            "an explicit off sends no probe at all"
        );
        assert_eq!(config.inactivity_timeout, None);

        let disabled = shellune_core::ConnectionDefaults::new(0, 3, 20).expect("valid");
        assert_eq!(client_config(&disabled.policy()).keepalive_interval, None);
        assert_eq!(
            client_config(&disabled.policy()).inactivity_timeout,
            None,
            "switching keepalive off does not switch an inactivity timer on"
        );
    }

    #[test]
    fn a_request_carries_the_policy_and_the_deadline_it_implies() {
        let request = ConnectRequest::new(
            "web.example.org",
            2222,
            "deploy",
            AuthMethod::password("hunter2"),
            PtySize::default(),
            KnownHostKey::Unknown,
        );
        assert_eq!(request.policy, ConnectionPolicy::default());
        assert_eq!(request.policy.connect_timeout(), CONNECT_TIMEOUT);

        let chosen = shellune_core::ConnectionDefaults::new(45, 5, 7)
            .expect("valid")
            .policy();
        let request = request.with_connection_policy(chosen);
        assert_eq!(
            request.policy.keepalive_interval(),
            Some(Duration::from_secs(45))
        );
        assert_eq!(request.policy.connect_timeout(), Duration::from_secs(7));

        let shortened = request.with_connect_timeout(Duration::from_secs(3));
        assert_eq!(
            shortened.policy.connect_timeout(),
            Duration::from_secs(3),
            "the deadline the dial uses is the policy's"
        );
        assert_eq!(
            shortened.policy.keepalive_interval(),
            Some(Duration::from_secs(45)),
            "changing the deadline leaves the keepalive choice alone"
        );
    }

    #[test]
    fn a_size_is_kept_inside_what_a_terminal_server_accepts() {
        assert_eq!(
            PtySize::new(0, 0),
            PtySize {
                cols: 1,
                rows: 1,
                pixel_width: 0,
                pixel_height: 0,
            }
        );
        assert_eq!(
            PtySize::new(4000, 4000),
            PtySize {
                cols: PtySize::MAX,
                rows: PtySize::MAX,
                pixel_width: 0,
                pixel_height: 0,
            }
        );
        assert_eq!(
            PtySize::default(),
            PtySize {
                cols: 80,
                rows: 24,
                pixel_width: 0,
                pixel_height: 0,
            }
        );
        let sized = PtySize {
            cols: 4000,
            rows: 0,
            pixel_width: 1280,
            pixel_height: 720,
        }
        .clamped();
        assert_eq!(sized, PtySize::new(PtySize::MAX, 1).with_pixels(1280, 720));
        assert_ne!(
            PtySize::new(80, 24).with_pixels(640, 384),
            PtySize::new(80, 24).with_pixels(720, 432),
            "pixel-only size changes must not be skipped"
        );
    }

    #[test]
    fn a_request_names_the_address_the_errors_will_use() {
        let request = ConnectRequest::new(
            "web.example.org",
            2222,
            "deploy",
            AuthMethod::password("hunter2"),
            PtySize::default(),
            KnownHostKey::Unknown,
        );
        assert_eq!(request.target(), "deploy@web.example.org:2222");
    }

    #[test]
    fn close_interrupts_a_silent_handshake_without_waiting_for_the_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let request = ConnectRequest::new(
            "127.0.0.1",
            listener.local_addr().unwrap().port(),
            "test",
            AuthMethod::password("unused"),
            PtySize::default(),
            KnownHostKey::Unknown,
        )
        .with_connection_policy(
            ConnectionPolicy::default().with_connect_timeout(Duration::from_secs(60)),
        );
        let mut session = RemoteSession::connect(request);
        let started = std::time::Instant::now();
        let _peer = loop {
            if let Ok((peer, _)) = listener.accept() {
                break peer;
            }
            assert!(started.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(1));
        };
        session.close();
        let closed = std::time::Instant::now();
        while !session.commands.is_closed() && closed.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            session.commands.is_closed(),
            "worker must stop during SSH banner wait"
        );
    }

    #[test]
    fn a_close_is_confirmed_by_the_worker_inside_the_bound() {
        // The worker never confirms anything it does not finish: closing a session
        // whose handshake is stuck against a silent socket still ends inside the
        // ack bound, because the worker itself abandons the stalled socket, and
        // the close carries no note - the disconnect ran its course (R7).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let request = ConnectRequest::new(
            "127.0.0.1",
            listener.local_addr().unwrap().port(),
            "test",
            AuthMethod::password("unused"),
            PtySize::default(),
            KnownHostKey::Unknown,
        )
        .with_connection_policy(
            ConnectionPolicy::default().with_connect_timeout(Duration::from_secs(60)),
        );
        let mut session = RemoteSession::connect(request);
        let started = std::time::Instant::now();
        let _peer = loop {
            if let Ok((peer, _)) = listener.accept() {
                break peer;
            }
            assert!(started.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(1));
        };

        let closing = std::time::Instant::now();
        session.close();

        assert!(
            closing.elapsed() < Duration::from_secs(3),
            "the close itself is bounded, it took {:?}",
            closing.elapsed()
        );
        assert!(
            session.close_notes().is_empty(),
            "a worker that answered inside the bound leaves nothing unsaid: {:?}",
            session.close_notes()
        );
        // Closing again changes nothing the first close already changed.
        session.close();
        assert!(session.close_notes().is_empty());
    }

    #[test]
    fn an_unreachable_address_fails_without_a_session() {
        // A port nothing listens on: the attempt must report a real transport
        // failure, and it must never report Connected first.
        let request = ConnectRequest::new(
            "127.0.0.1",
            1,
            "nobody",
            AuthMethod::password("hunter2"),
            PtySize::default(),
            KnownHostKey::Trusted {
                fingerprint: "SHA256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            },
        );
        let mut session = RemoteSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let events = session.drain();
            for event in &events {
                match event {
                    RemoteEvent::Failed(error) => {
                        assert!(
                            error.is_transport_failure(),
                            "port 1 refuses the connection: {error}"
                        );
                        assert!(!error.to_string().contains("hunter2"));
                        return;
                    }
                    RemoteEvent::Connected => {
                        panic!("an unreachable host must never report a live session")
                    }
                    _ => {}
                }
            }
            if std::time::Instant::now() > deadline {
                panic!("the attempt neither failed nor connected");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_write_after_the_attempt_ended_reports_the_closed_channel() {
        let request = ConnectRequest::new(
            "127.0.0.1",
            1,
            "nobody",
            AuthMethod::password("hunter2"),
            PtySize::default(),
            KnownHostKey::Unknown,
        );
        let mut session = RemoteSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if session
                .drain()
                .iter()
                .any(|event| matches!(event, RemoteEvent::Failed(_)))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // The thread is gone, so the command channel is closed and writing says so
        // instead of silently dropping the bytes.
        let mut closed = false;
        for _ in 0..100 {
            if session.write(b"x").is_err() {
                closed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(closed, "a write to an ended attempt must report itself");
    }

    #[test]
    fn ssh_server_receives_initial_and_pixel_only_pty_pixel_dimensions() {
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
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[19; 32]));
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

        let initial = PtySize::new(96, 30).with_pixels(864, 540);
        let request = ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("secret"),
            initial,
            known,
        );
        let mut session = RemoteSession::connect(request);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if session
                .drain()
                .iter()
                .any(|event| matches!(event, RemoteEvent::Connected))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "direct SSH session did not connect"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("pty", 96, 30, 864, 540)
        );

        let full_resize = PtySize::new(120, 40).with_pixels(1080, 720);
        session.resize(full_resize).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("resize", 120, 40, 1080, 720)
        );

        // Pixel-only resize (same cols/rows, e.g. font/DPI change).
        let pixel_only = PtySize::new(120, 40).with_pixels(1200, 800);
        session.resize(pixel_only).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("resize", 120, 40, 1200, 800)
        );

        session.close();
        let _ = runtime.block_on(server_task);
    }

    #[test]
    fn keyboard_interactive_multi_step_partial_success_and_outcomes() {
        use russh::server;

        struct MfaPeer {
            stage: u8,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for MfaPeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _user: &str,
                password: &str,
            ) -> Result<server::Auth, Self::Error> {
                if password == "first-factor" {
                    let mut methods = MethodSet::empty();
                    methods.push(MethodKind::KeyboardInteractive);
                    Ok(server::Auth::Reject {
                        proceed_with_methods: Some(methods),
                        partial_success: true,
                    })
                } else {
                    Ok(server::Auth::reject())
                }
            }

            async fn auth_keyboard_interactive<'a>(
                &'a mut self,
                _user: &str,
                _submethods: &str,
                response: Option<server::Response<'a>>,
            ) -> Result<server::Auth, Self::Error> {
                match self.stage {
                    0 => {
                        // RFC 4256 empty prompt round: client must auto-reply without blocking UI.
                        self.stage = 1;
                        Ok(server::Auth::Partial {
                            name: std::borrow::Cow::Borrowed("Banner"),
                            instructions: std::borrow::Cow::Borrowed(""),
                            prompts: std::borrow::Cow::Borrowed(&[]),
                        })
                    }
                    1 => {
                        assert!(
                            response.is_some_and(|r| r.count() == 0),
                            "empty InfoRequest must receive zero responses"
                        );
                        self.stage = 2;
                        Ok(server::Auth::Partial {
                            name: std::borrow::Cow::Borrowed("Two-Factor Verification"),
                            instructions: std::borrow::Cow::Borrowed(
                                "Enter your username tag and 6-digit code.",
                            ),
                            prompts: std::borrow::Cow::Owned(vec![
                                (std::borrow::Cow::Borrowed("Tag: "), true),
                                (std::borrow::Cow::Borrowed("OTP code: "), false),
                            ]),
                        })
                    }
                    _ => {
                        let answers: Vec<String> = response
                            .map(|r| {
                                r.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if answers == ["ops", "654321"] {
                            Ok(server::Auth::Accept)
                        } else {
                            Ok(server::Auth::reject())
                        }
                    }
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
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[31; 32]));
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
            for _ in 0..4 {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let config = Arc::clone(&config);
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(
                        config,
                        socket,
                        MfaPeer {
                            stage: 0,
                            channels: Vec::new(),
                        },
                    )
                    .await
                    {
                        let _ = running.await;
                    }
                });
            }
        });

        let wait_event = |session: &mut RemoteSession| -> RemoteEvent {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                for event in session.drain() {
                    match event {
                        RemoteEvent::AuthChallenge(_)
                        | RemoteEvent::Connected
                        | RemoteEvent::Failed(_) => return event,
                        _ => {}
                    }
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for auth event"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        // 1. Success path: password partial_success -> empty prompt -> 2 prompts -> Connected.
        let mut ok_session = RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("first-factor"),
            PtySize::default(),
            known.clone(),
        ));
        let RemoteEvent::AuthChallenge(challenge) = wait_event(&mut ok_session) else {
            panic!("expected AuthChallenge after partial_success");
        };
        assert_eq!(challenge.name, "Two-Factor Verification");
        assert_eq!(challenge.prompts.len(), 2);
        assert!(challenge.prompts[0].echo);
        assert!(!challenge.prompts[1].echo);
        assert!(ok_session.answer_auth_challenge(Some(vec![
            SecretString::new("ops"),
            SecretString::new("654321"),
        ])));
        assert!(matches!(
            wait_event(&mut ok_session),
            RemoteEvent::Connected
        ));
        ok_session.close();

        // 2. Wrong response path: server rejects cleanly without leaking the secret answer.
        let mut bad_session = RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("first-factor"),
            PtySize::default(),
            known.clone(),
        ));
        assert!(matches!(
            wait_event(&mut bad_session),
            RemoteEvent::AuthChallenge(_)
        ));
        assert!(bad_session.answer_auth_challenge(Some(vec![
            SecretString::new("ops"),
            SecretString::new("super-wrong-otp-999"),
        ])));
        match wait_event(&mut bad_session) {
            RemoteEvent::Failed(error) => {
                assert_eq!(error, ConnectError::AuthRejected);
                assert!(!error.to_string().contains("super-wrong-otp-999"));
            }
            other => panic!("expected AuthRejected, got {other:?}"),
        }
        bad_session.close();

        // 3. Cancel path: user cancels prompt -> AuthChallengeCancelled.
        let mut cancel_session = RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("first-factor"),
            PtySize::default(),
            known.clone(),
        ));
        assert!(matches!(
            wait_event(&mut cancel_session),
            RemoteEvent::AuthChallenge(_)
        ));
        assert!(cancel_session.answer_auth_challenge(None));
        assert!(matches!(
            wait_event(&mut cancel_session),
            RemoteEvent::Failed(ConnectError::AuthChallengeCancelled)
        ));
        cancel_session.close();

        // 4. Timeout path: unanswered prompt expires -> AuthChallengeTimedOut.
        let mut timeout_session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "alice",
                AuthMethod::password("first-factor"),
                PtySize::default(),
                known,
            )
            .with_auth_challenge_timeout(Duration::from_millis(120)),
        );
        assert!(matches!(
            wait_event(&mut timeout_session),
            RemoteEvent::AuthChallenge(_)
        ));
        assert!(matches!(
            wait_event(&mut timeout_session),
            RemoteEvent::Failed(ConnectError::AuthChallengeTimedOut)
        ));
        timeout_session.close();

        server_task.abort();
    }

    #[cfg(unix)]
    #[test]
    fn agent_forwarding_policy_rejection_bridging_and_error_handling() {
        use russh::keys::agent::client::AgentClient;
        use russh::server;

        #[derive(Clone, Copy)]
        enum Mode {
            ProbeUnsolicited,
            RefuseAgentReq,
            AcceptAndReadAgent,
        }

        struct AgentPeer {
            mode: Mode,
            saw_agent_req: Arc<std::sync::atomic::AtomicBool>,
            probe_result: std::sync::mpsc::Sender<Result<Vec<String>, String>>,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for AgentPeer {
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
                match self.mode {
                    Mode::AcceptAndReadAgent => {
                        session.channel_success(channel)?;
                        Ok(true)
                    }
                    Mode::RefuseAgentReq | Mode::ProbeUnsolicited => {
                        session.channel_failure(channel)?;
                        Ok(false)
                    }
                }
            }

            async fn shell_request(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)?;
                let handle = session.handle();
                let tx = self.probe_result.clone();
                let mode = self.mode;
                tokio::spawn(async move {
                    match mode {
                        Mode::ProbeUnsolicited | Mode::AcceptAndReadAgent => {
                            match handle.channel_open_agent().await {
                                Ok(agent_channel) => {
                                    let mut client =
                                        AgentClient::connect(agent_channel.into_stream());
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
                        }
                        Mode::RefuseAgentReq => {
                            let _ = tx.send(Ok(Vec::new()));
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
        let host_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[33; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: host_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let agent_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[35; 32]));
        let expected_fp = agent_key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        let mock_agent =
            crate::agent::test_agent::IdentityMockAgent::start(&runtime, agent_key.public_key());

        let start_server = |mode: Mode| {
            let config = Arc::new(server::Config {
                keys: vec![host_key.clone()],
                inactivity_timeout: Some(Duration::from_secs(10)),
                ..Default::default()
            });
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let saw_agent_req = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let saw_clone = Arc::clone(&saw_agent_req);
            let (tx, rx) = std::sync::mpsc::channel();
            let task = runtime.spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let running = server::run_stream(
                    config,
                    socket,
                    AgentPeer {
                        mode,
                        saw_agent_req: saw_clone,
                        probe_result: tx,
                        channels: Vec::new(),
                    },
                )
                .await
                .unwrap();
                let _ = running.await;
            });
            (port, saw_agent_req, rx, task)
        };

        // Case 1: Disabled (default) — server never sees agent_request AND unsolicited
        // channel_open_agent is explicitly rejected with AdministrativelyProhibited.
        {
            let _sock = crate::agent::test_agent::EnvSockGuard::set(mock_agent.path());
            let (port, saw_req, rx, task) = start_server(Mode::ProbeUnsolicited);
            let mut session = RemoteSession::connect(ConnectRequest::new(
                "127.0.0.1",
                port,
                "alice",
                AuthMethod::password("secret"),
                PtySize::default(),
                known.clone(),
            ));
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !session
                .drain()
                .iter()
                .any(|event| matches!(event, RemoteEvent::Connected))
            {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            let probe = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let err = probe.expect_err("disabled session must reject unsolicited agent channel");
            assert!(
                err.contains("AdministrativelyProhibited"),
                "expected AdministrativelyProhibited, got {err}"
            );
            assert!(
                !saw_req.load(Ordering::SeqCst),
                "disabled session must not send auth-agent-req@openssh.com"
            );
            session.close();
            task.abort();
        }

        // Case 2: Enabled — server receives agent_request, opens agent channel, and reads
        // the exact identity from the local agent.
        {
            let _sock = crate::agent::test_agent::EnvSockGuard::set(mock_agent.path());
            let (port, saw_req, rx, task) = start_server(Mode::AcceptAndReadAgent);
            let mut session = RemoteSession::connect(
                ConnectRequest::new(
                    "127.0.0.1",
                    port,
                    "alice",
                    AuthMethod::password("secret"),
                    PtySize::default(),
                    known.clone(),
                )
                .with_forward_agent(true),
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut saw_connected = false;
            let mut saw_ready = false;
            while !(saw_connected && saw_ready) {
                for event in session.drain() {
                    match event {
                        RemoteEvent::Connected => saw_connected = true,
                        RemoteEvent::AgentForward(AgentForwardStatus::Ready { .. }) => {
                            saw_ready = true;
                        }
                        RemoteEvent::Failed(error) => panic!("unexpected failure: {error}"),
                        _ => {}
                    }
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(saw_req.load(Ordering::SeqCst));
            let ids = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .expect("server must reach forwarded local agent");
            assert_eq!(ids, vec![expected_fp.clone()]);
            session.close();
            task.abort();
        }

        // Case 3: Server refuses agent_request — reports AgentForwardStatus::Failed
        // while keeping the SSH session connected.
        {
            let _sock = crate::agent::test_agent::EnvSockGuard::set(mock_agent.path());
            let (port, saw_req, _rx, task) = start_server(Mode::RefuseAgentReq);
            let mut session = RemoteSession::connect(
                ConnectRequest::new(
                    "127.0.0.1",
                    port,
                    "alice",
                    AuthMethod::password("secret"),
                    PtySize::default(),
                    known.clone(),
                )
                .with_forward_agent(true),
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut saw_connected = false;
            let mut saw_failed = false;
            while !(saw_connected && saw_failed) {
                for event in session.drain() {
                    match event {
                        RemoteEvent::Connected => saw_connected = true,
                        RemoteEvent::AgentForward(AgentForwardStatus::Failed {
                            reason, ..
                        }) => {
                            assert!(reason.contains("refused"), "{reason}");
                            saw_failed = true;
                        }
                        RemoteEvent::Failed(error) => panic!("session must not crash: {error}"),
                        _ => {}
                    }
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(saw_req.load(Ordering::SeqCst));
            session.close();
            task.abort();
        }

        // Case 4: Local agent unavailable — reports AgentForwardStatus::Failed, does not
        // send agent_request, and keeps the SSH session connected.
        {
            let missing = std::env::temp_dir().join(format!(
                "shellune-missing-agent-{}.sock",
                uuid::Uuid::new_v4()
            ));
            let _sock = crate::agent::test_agent::EnvSockGuard::set(&missing);
            let (port, saw_req, _rx, task) = start_server(Mode::RefuseAgentReq);
            let mut session = RemoteSession::connect(
                ConnectRequest::new(
                    "127.0.0.1",
                    port,
                    "alice",
                    AuthMethod::password("secret"),
                    PtySize::default(),
                    known,
                )
                .with_forward_agent(true),
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let mut saw_connected = false;
            let mut saw_failed = false;
            while !(saw_connected && saw_failed) {
                for event in session.drain() {
                    match event {
                        RemoteEvent::Connected => saw_connected = true,
                        RemoteEvent::AgentForward(AgentForwardStatus::Failed { .. }) => {
                            saw_failed = true;
                        }
                        RemoteEvent::Failed(error) => panic!("session must not crash: {error}"),
                        _ => {}
                    }
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!saw_req.load(Ordering::SeqCst));
            session.close();
            task.abort();
        }
    }

    #[cfg(unix)]
    #[test]
    fn agent_rsa_auth_negotiates_sha2_in_agent_and_auto_modes() {
        use russh::server;

        struct RsaSha2OnlyPeer {
            allowed: ssh_key::PublicKey,
            channels: Vec<russh::Channel<server::Msg>>,
        }

        impl server::Handler for RsaSha2OnlyPeer {
            type Error = russh::Error;

            async fn auth_publickey_offered(
                &mut self,
                _: &str,
                public_key: &ssh_key::PublicKey,
            ) -> Result<server::Auth, Self::Error> {
                if public_key == &self.allowed {
                    Ok(server::Auth::Accept)
                } else {
                    Ok(server::Auth::reject())
                }
            }

            async fn auth_publickey(
                &mut self,
                _: &str,
                public_key: &ssh_key::PublicKey,
            ) -> Result<server::Auth, Self::Error> {
                if public_key == &self.allowed {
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

        let _env_lock = crate::agent::test_agent::env_lock();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let rsa_key =
            crate::keys::generate(crate::keys::ManagedKeyKind::Rsa3072).expect("generate RSA key");
        let Some(agent) = crate::agent::test_agent::InspectingSshAgent::start(&runtime, &rsa_key)
        else {
            eprintln!("SKIPPED agent_rsa_auth_negotiates_sha2: ssh-agent binary unavailable");
            return;
        };
        let _sock = crate::agent::test_agent::EnvSockGuard::set(agent.path());

        let host_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[41; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: host_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let preferred = russh::Preferred {
            key: std::borrow::Cow::Borrowed(&[
                russh::keys::Algorithm::Ed25519,
                russh::keys::Algorithm::Rsa {
                    hash: Some(HashAlg::Sha512),
                },
                russh::keys::Algorithm::Rsa {
                    hash: Some(HashAlg::Sha256),
                },
            ]),
            ..Default::default()
        };
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            preferred,
            inactivity_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let allowed = rsa_key.public_key().clone();
        let server_task = runtime.spawn(async move {
            for _ in 0..2 {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let config = Arc::clone(&config);
                let allowed = allowed.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(
                        config,
                        socket,
                        RsaSha2OnlyPeer {
                            allowed,
                            channels: Vec::new(),
                        },
                    )
                    .await
                    {
                        let _ = running.await;
                    }
                });
            }
        });

        for auth in [
            AuthMethod::agent(AgentKind::UnixSocket),
            AuthMethod::auto(Some(AgentKind::UnixSocket), Vec::new(), None),
        ] {
            let mut session = RemoteSession::connect(ConnectRequest::new(
                "127.0.0.1",
                port,
                "alice",
                auth,
                PtySize::default(),
                known.clone(),
            ));
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let mut connected = false;
                for event in session.drain() {
                    match event {
                        RemoteEvent::Connected => connected = true,
                        RemoteEvent::Failed(error) => {
                            panic!("RSA SHA-2 agent authentication failed: {error}");
                        }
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
        }

        let flags = agent.sign_flags();
        assert!(
            flags.len() >= 2,
            "expected sign requests for both Agent and Auto modes, got {flags:?}"
        );
        assert!(
            flags.iter().all(|f| (*f & 0x06) != 0),
            "every RSA agent sign request must negotiate SHA-2 (0x02 or 0x04), got {flags:?}"
        );
        server_task.abort();
    }

    #[test]
    fn has_remaining_transport_holders_handles_primary_release_without_off_by_one() {
        let (commands, _rx) = unbounded_channel();
        let active_extra_shells = Arc::new(AtomicUsize::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let primary_released = Arc::new(AtomicBool::new(false));
        let transport = SharedSshTransport::new(Arc::new(SharedTransportInner::new(
            commands,
            crate::transport::Cancel::new(),
            None,
            "alice@127.0.0.1:22".to_owned(),
            CLOSE_ACK_TIMEOUT,
            "connection",
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&active_extra_shells),
            alive,
            Arc::clone(&primary_released),
        )));
        let weak = transport.downgrade();

        // Only primary holds transport (strong_count=1, primary_released=false).
        assert!(!has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));

        // Cloning once yields an external holder (strong_count=2, primary_released=false).
        let clone = transport.clone();
        assert!(has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));

        // Releasing primary (primary_released=true, strong_count drops 2 -> 1) MUST still
        // report true for the single remaining clone holder (no off-by-one bug).
        transport.mark_primary_released();
        assert!(has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));
        drop(transport);
        assert!(has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));

        // Dropping the final clone yields false (strong_count=0, active_extra_shells=0).
        drop(clone);
        assert!(!has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));

        // Active extra shells still keep the helper true.
        active_extra_shells.store(1, Ordering::SeqCst);
        assert!(has_remaining_transport_holders(
            &weak,
            &primary_released,
            &active_extra_shells
        ));
    }

    #[test]
    fn shared_transport_exec_bounded_handles_io_truncation_timeout_cancel_and_nonblocking() {
        use russh::server;

        struct ExecPeer {
            shell_channel: Option<russh::ChannelId>,
            stdin_buffers: HashMap<russh::ChannelId, Vec<u8>>,
            echo_stdin_channels: std::collections::HashSet<russh::ChannelId>,
        }

        impl server::Handler for ExecPeer {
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
                _channel: russh::Channel<server::Msg>,
                reply: server::ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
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
                self.shell_channel = Some(channel);
                session.channel_success(channel)
            }

            async fn exec_request(
                &mut self,
                channel: russh::ChannelId,
                data: &[u8],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                let cmd = String::from_utf8_lossy(data).into_owned();
                match cmd.as_str() {
                    "ok-io" => {
                        session.channel_success(channel)?;
                        session.data(channel, b"hello-out\n".as_slice())?;
                        session.extended_data(channel, 1, b"hello-err\n".as_slice())?;
                        session.exit_status_request(channel, 7)?;
                        session.eof(channel)?;
                        session.close(channel)?;
                    }
                    "echo-stdin" => {
                        self.echo_stdin_channels.insert(channel);
                        self.stdin_buffers.insert(channel, Vec::new());
                        session.channel_success(channel)?;
                    }
                    "flood" => {
                        session.channel_success(channel)?;
                        let handle = session.handle();
                        tokio::spawn(async move {
                            let chunk = vec![b'X'; 4096];
                            for _ in 0..64 {
                                if handle.data(channel, chunk.clone()).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                            let _ = handle.exit_status_request(channel, 0).await;
                            let _ = handle.eof(channel).await;
                            let _ = handle.close(channel).await;
                        });
                    }
                    "hang" => {
                        session.channel_success(channel)?;
                        // Deliberately never replies until client closes/times out.
                    }
                    "slow-open" => {
                        // Delay accepting the exec request itself; if the client loop
                        // awaited open_exec_channel inline, PTY and other execs would block.
                        let handle = session.handle();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            let _ = handle.channel_success(channel).await;
                            let _ = handle.data(channel, b"late".as_slice()).await;
                            let _ = handle.eof(channel).await;
                            let _ = handle.close(channel).await;
                        });
                    }
                    "refuse" => {
                        session.channel_failure(channel)?;
                    }
                    _ => {
                        session.channel_success(channel)?;
                        session.data(channel, cmd.into_bytes())?;
                        session.exit_status_request(channel, 0)?;
                        session.eof(channel)?;
                        session.close(channel)?;
                    }
                }
                Ok(())
            }

            async fn data(
                &mut self,
                channel: russh::ChannelId,
                data: &[u8],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                if self.shell_channel == Some(channel) {
                    session.data(channel, data.to_vec())?;
                } else if self.echo_stdin_channels.contains(&channel)
                    && let Some(buf) = self.stdin_buffers.get_mut(&channel)
                {
                    buf.extend_from_slice(data);
                }
                Ok(())
            }

            async fn channel_eof(
                &mut self,
                channel: russh::ChannelId,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                if self.echo_stdin_channels.remove(&channel) {
                    let received = self.stdin_buffers.remove(&channel).unwrap_or_default();
                    session.data(channel, received)?;
                    session.exit_status_request(channel, 0)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                }
                Ok(())
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let host_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[55; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: host_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            inactivity_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = runtime.spawn(async move {
            if let Ok((socket, _)) = listener.accept().await
                && let Ok(running) = server::run_stream(
                    config,
                    socket,
                    ExecPeer {
                        shell_channel: None,
                        stdin_buffers: HashMap::new(),
                        echo_stdin_channels: std::collections::HashSet::new(),
                    },
                )
                .await
            {
                let _ = running.await;
            }
        });

        let mut session = RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            known,
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(error) => panic!("connect failed: {error}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }

        let transport = session
            .shared_transport()
            .expect("connected session has shared transport");

        runtime.block_on(async {
            // 1. Normal stdout + stderr + exit status.
            let out = transport
                .exec_bounded("ok-io", None, Duration::from_secs(3), 4096)
                .await
                .expect("ok-io succeeds");
            assert_eq!(out.stdout_lossy(), "hello-out\n");
            assert_eq!(out.stderr_lossy(), "hello-err\n");
            assert_eq!(out.exit_status, Some(7));
            assert!(!out.truncated());
            assert!(!out.succeeded());

            // 2. Stdin delivery + EOF.
            let echoed = transport
                .exec_bounded(
                    "echo-stdin",
                    Some(b"line1\nline2\n"),
                    Duration::from_secs(3),
                    4096,
                )
                .await
                .expect("echo-stdin succeeds");
            assert_eq!(echoed.stdout, b"line1\nline2\n");
            assert!(echoed.succeeded());

            // 3. Max-bytes truncation stops runaway producer promptly.
            let truncated = transport
                .exec_bounded("flood", None, Duration::from_secs(3), 5000)
                .await
                .expect("flood truncates cleanly");
            assert_eq!(truncated.stdout.len(), 5000);
            assert!(truncated.stdout_truncated);
            assert!(truncated.truncated());

            // 4. Timeout.
            let err = transport
                .exec_bounded("hang", None, Duration::from_millis(120), 4096)
                .await
                .expect_err("hang must time out");
            assert!(matches!(err, ExecError::Timeout(_)), "{err:?}");

            // 5. Cooperative cancel.
            let cancel = crate::transport::Cancel::new();
            let cancel_clone = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                cancel_clone.fire();
            });
            let err = transport
                .exec_bounded_cancellable("hang", None, Duration::from_secs(5), 4096, &cancel)
                .await
                .expect_err("hang must cancel");
            assert_eq!(err, ExecError::Cancelled);

            // 6. Server refusal -> ExecError::Unavailable.
            let err = transport
                .exec_bounded("refuse", None, Duration::from_secs(3), 4096)
                .await
                .expect_err("refuse must fail");
            assert!(matches!(err, ExecError::Unavailable(_)), "{err:?}");

            // 7. Non-blocking proof: a slow-opening exec must not block a fast exec or PTY.
            let slow_transport = transport.clone();
            let slow_cancel = crate::transport::Cancel::new();
            let slow_cancel_for_task = slow_cancel.clone();
            let slow_task = tokio::spawn(async move {
                slow_transport
                    .exec_bounded_cancellable(
                        "slow-open",
                        None,
                        Duration::from_secs(5),
                        4096,
                        &slow_cancel_for_task,
                    )
                    .await
            });
            tokio::time::sleep(Duration::from_millis(40)).await;
            let started = std::time::Instant::now();
            let fast = transport
                .exec_bounded("fast-ping", None, Duration::from_millis(800), 4096)
                .await
                .expect("fast exec must not be blocked by slow-open");
            assert_eq!(fast.stdout_lossy(), "fast-ping");
            assert!(
                started.elapsed() < Duration::from_millis(800),
                "fast exec took {:?}",
                started.elapsed()
            );
            slow_cancel.fire();
            let _ = slow_task.await;
        });

        // Primary PTY still echoes cleanly after all exec traffic.
        session.write(b"pty-ok").expect("pty write");
        let pty_deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut pty_buf = Vec::new();
        while std::time::Instant::now() < pty_deadline {
            for event in session.drain() {
                if let RemoteEvent::Data(bytes) = event {
                    pty_buf.extend_from_slice(&bytes);
                }
            }
            if pty_buf == b"pty-ok" {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pty_buf, b"pty-ok");

        // Closing the primary shell while holding `SharedSshTransport` keeps the transport
        // alive in the multiplexed loop, where `exec_bounded` continues to work.
        session.close();
        let after_primary = runtime
            .block_on(transport.exec_bounded("fast-ping", None, Duration::from_secs(2), 1024))
            .expect("transport stays alive after primary shell close");
        assert_eq!(after_primary.stdout_lossy(), "fast-ping");

        // A disconnected/shut-down transport reports ExecError::ConnectionLost immediately.
        let (dead_tx, dead_rx) = unbounded_channel();
        drop(dead_rx);
        let dead_transport = SharedSshTransport::new(Arc::new(SharedTransportInner::new(
            dead_tx,
            crate::transport::Cancel::new(),
            None,
            "alice@127.0.0.1:22".to_owned(),
            CLOSE_ACK_TIMEOUT,
            "connection",
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        )));
        let closed_err = runtime
            .block_on(dead_transport.exec_bounded("fast-ping", None, Duration::from_secs(1), 1024))
            .expect_err("closed transport must fail");
        assert!(matches!(closed_err, ExecError::ConnectionLost(_)));

        drop(transport);
        server_task.abort();
    }

    #[test]
    fn shared_transport_exec_bounded_reports_connection_lost_when_peer_drops_mid_command() {
        use russh::server;

        struct DropMidExecPeer {
            drop_now: Arc<tokio::sync::Notify>,
        }

        impl server::Handler for DropMidExecPeer {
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
                _channel: russh::Channel<server::Msg>,
                reply: server::ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
                Ok(())
            }

            async fn exec_request(
                &mut self,
                channel: russh::ChannelId,
                _: &[u8],
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                session.channel_success(channel)?;
                session.data(channel, b"partial-before-drop".as_slice())?;
                // Drop the carrier abruptly without sending ExitStatus or ChannelMsg::Close.
                self.drop_now.notify_one();
                Ok(())
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let host_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[77; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: host_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            inactivity_timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_task = runtime.spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let (mut proxy_side, server_side) = tokio::io::duplex(64 * 1024);
                let bridge = tokio::spawn(async move {
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut proxy_side).await;
                });
                let drop_now = Arc::new(tokio::sync::Notify::new());
                let drop_wait = Arc::clone(&drop_now);
                if let Ok(running) =
                    server::run_stream(config, server_side, DropMidExecPeer { drop_now }).await
                {
                    tokio::spawn(async move {
                        let _ = running.await;
                    });
                    drop_wait.notified().await;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    // Aborting the TCP bridge drops `socket` abruptly without sending
                    // SSH ExitStatus or ChannelMsg::Close.
                    bridge.abort();
                }
            }
        });

        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "alice",
                AuthMethod::password("secret"),
                PtySize::default(),
                known,
            )
            .without_shell(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(error) => panic!("connect failed: {error}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }

        let transport = session
            .shared_transport()
            .expect("connected session has shared transport");
        let result = runtime.block_on(transport.exec_bounded(
            "drop-mid-command",
            None,
            Duration::from_secs(3),
            4096,
        ));
        assert!(
            matches!(result, Err(ExecError::ConnectionLost(_))),
            "mid-command carrier drop must return ExecError::ConnectionLost, got {result:?}"
        );

        drop(transport);
        session.close();
        server_task.abort();
    }
}
