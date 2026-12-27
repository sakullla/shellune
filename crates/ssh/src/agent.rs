//! Reaching the three system agents Shellune supports (R4).
//!
//! The three are different transports to the same protocol, and each one is named
//! when it cannot be used:
//!
//! * SSH_AUTH_SOCK, the Unix socket agent, including macOS;
//! * the Windows OpenSSH named pipe, which is what ssh-agent.exe serves;
//! * Pageant, the PuTTY agent on Windows.
//!
//! A build can only reach the agents of its own platform, so the other two report
//! that they are unavailable here rather than pretending to have tried. Nothing in
//! this module ever holds a private key: the agent signs, and only public identities
//! and signatures cross this boundary.

use std::sync::{Arc, Mutex};

use russh::client::{self, ChannelOpenHandle};
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::{Channel, ChannelOpenFailure};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

use crate::error::ConnectError;

/// The agent type-restricted to one boxed stream, so one code path can serve all
/// three transports.
pub type DynamicAgent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

/// Name of the Windows OpenSSH agent pipe.
///
/// ssh-agent.exe creates exactly this name, and ssh-add.exe talks to it, so using it
/// means "the agent Windows already runs" rather than a Shellune specific one.
#[cfg(windows)]
pub const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// The agent a fresh connection attempt uses on this platform.
#[must_use]
pub fn default_kind() -> shellune_core::AgentKind {
    if cfg!(windows) {
        shellune_core::AgentKind::OpenSshPipe
    } else {
        shellune_core::AgentKind::UnixSocket
    }
}

/// Connects to one of the supported agents.
///
/// # Errors
///
/// Returns [ConnectError::AgentUnavailable] with the reason the system gave, which
/// is what separates "no agent is running" from "this build cannot reach that agent
/// on this platform".
pub async fn connect(kind: shellune_core::AgentKind) -> Result<DynamicAgent, ConnectError> {
    match kind {
        shellune_core::AgentKind::UnixSocket => connect_unix_socket().await,
        shellune_core::AgentKind::OpenSshPipe => connect_openssh_pipe().await,
        shellune_core::AgentKind::Pageant => connect_pageant().await,
    }
}

#[cfg(unix)]
async fn connect_unix_socket() -> Result<DynamicAgent, ConnectError> {
    AgentClient::connect_env()
        .await
        .map(AgentClient::dynamic)
        .map_err(|error| ConnectError::AgentUnavailable {
            agent: shellune_core::AgentKind::UnixSocket,
            reason: agent_reason(&error),
        })
}

#[cfg(not(unix))]
async fn connect_unix_socket() -> Result<DynamicAgent, ConnectError> {
    Err(ConnectError::AgentUnavailable {
        agent: shellune_core::AgentKind::UnixSocket,
        reason: "SSH_AUTH_SOCK only exists on Unix builds, and this is not one".to_owned(),
    })
}

#[cfg(windows)]
async fn connect_openssh_pipe() -> Result<DynamicAgent, ConnectError> {
    AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE)
        .await
        .map(AgentClient::dynamic)
        .map_err(|error| ConnectError::AgentUnavailable {
            agent: shellune_core::AgentKind::OpenSshPipe,
            reason: agent_reason(&error),
        })
}

#[cfg(not(windows))]
async fn connect_openssh_pipe() -> Result<DynamicAgent, ConnectError> {
    Err(ConnectError::AgentUnavailable {
        agent: shellune_core::AgentKind::OpenSshPipe,
        reason: "the OpenSSH agent pipe only exists on Windows".to_owned(),
    })
}

#[cfg(windows)]
async fn connect_pageant() -> Result<DynamicAgent, ConnectError> {
    AgentClient::connect_pageant()
        .await
        .map(AgentClient::dynamic)
        .map_err(|error| ConnectError::AgentUnavailable {
            agent: shellune_core::AgentKind::Pageant,
            reason: agent_reason(&error),
        })
}

#[cfg(not(windows))]
async fn connect_pageant() -> Result<DynamicAgent, ConnectError> {
    Err(ConnectError::AgentUnavailable {
        agent: shellune_core::AgentKind::Pageant,
        reason: "Pageant only exists on Windows".to_owned(),
    })
}

/// Measures one agent: whether it can be reached and how many identities it holds.
///
/// Reachability alone is not enough to tell the user anything useful — an agent that
/// answers with no key behaves exactly like an agent that is not running, from a
/// connection's point of view. This is the call a diagnostic or a test makes to say
/// which of the two it is.
///
/// # Errors
///
/// Returns [ConnectError::AgentUnavailable] when the agent cannot be reached and the
/// same error with the agent's own reason when it cannot be asked for its keys.
pub async fn probe(kind: shellune_core::AgentKind) -> Result<usize, ConnectError> {
    let mut client = connect(kind).await?;
    let identities =
        client
            .request_identities()
            .await
            .map_err(|error| ConnectError::AgentUnavailable {
                agent: kind,
                reason: error.to_string(),
            })?;
    Ok(identities.len())
}

/// The system's own words for why the agent could not be reached.
///
/// The agent protocol carries identities and signatures, never a secret, so its
/// error text is safe to show; it is kept verbatim because "the pipe does not exist"
/// and "the socket path is empty" need different fixes.
fn agent_reason(error: &russh::keys::Error) -> String {
    error.to_string()
}

/// What a session's SSH agent forwarding is doing, for the session bar and notices (R1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentForwardStatus {
    /// No forwarding was requested for this session.
    Off,
    /// The `auth-agent-req@openssh.com` request is in flight.
    Enabling,
    /// The server accepted agent forwarding and inbound channels are bridged to the local agent.
    Ready {
        /// The local agent backend bridged for this session.
        agent: shellune_core::AgentKind,
    },
    /// Agent forwarding could not be enabled or lost access to the local agent.
    ///
    /// The SSH session itself keeps running without agent forwarding.
    Failed {
        /// What went wrong.
        reason: String,
        /// What the user can do next.
        next_step: String,
    },
}

impl AgentForwardStatus {
    /// Whether SSH agent forwarding is active for this session.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

impl std::fmt::Display for AgentForwardStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => formatter.write_str("SSH agent forwarding is off"),
            Self::Enabling => formatter.write_str("SSH agent forwarding is being requested"),
            Self::Ready { agent } => {
                write!(
                    formatter,
                    "SSH agent forwarding is ready ({})",
                    agent.label()
                )
            }
            Self::Failed { reason, .. } => formatter.write_str(reason),
        }
    }
}

struct AgentGateInner {
    enabled: bool,
    kind: shellune_core::AgentKind,
    armed: bool,
    closed: bool,
    tasks: Vec<JoinHandle<()>>,
}

/// Per-session SSH agent forwarding gate shared between the SSH handler and session loop (R1).
///
/// Any session with forwarding disabled — including every intermediate jump hop —
/// uses a rejecting gate so unsolicited `auth-agent@openssh.com` channel opens from
/// a server are always explicitly rejected instead of falling through to russh's default accept.
pub(crate) struct AgentForwardGate {
    inner: Mutex<AgentGateInner>,
    events: UnboundedSender<AgentForwardStatus>,
}

impl AgentForwardGate {
    /// Creates a gate and its status channel for one target session.
    pub(crate) fn channel(
        enabled: bool,
        kind: shellune_core::AgentKind,
    ) -> (Arc<Self>, UnboundedReceiver<AgentForwardStatus>) {
        let (events, receiver) = unbounded_channel();
        (
            Arc::new(Self {
                inner: Mutex::new(AgentGateInner {
                    enabled,
                    kind,
                    armed: false,
                    closed: false,
                    tasks: Vec::new(),
                }),
                events,
            }),
            receiver,
        )
    }

    /// Creates a gate that unconditionally rejects all inbound agent channels.
    ///
    /// Intermediate jump hops always use this gate so an intermediate bastion can
    /// never open an agent channel even when the final target has agent forwarding enabled.
    pub(crate) fn rejecting() -> Arc<Self> {
        let (gate, _receiver) = Self::channel(false, default_kind());
        gate
    }

    /// Whether this session requested SSH agent forwarding.
    pub(crate) fn enabled(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.enabled && !inner.closed)
            .unwrap_or(false)
    }

    /// Which local agent backend this gate bridges to when enabled.
    pub(crate) fn kind(&self) -> shellune_core::AgentKind {
        self.inner
            .lock()
            .map(|inner| inner.kind)
            .unwrap_or_else(|_| default_kind())
    }

    /// Arms the gate right before sending `auth-agent-req@openssh.com`.
    pub(crate) fn arm(&self) -> bool {
        let armed = self
            .inner
            .lock()
            .map(|mut inner| {
                if inner.enabled && !inner.closed {
                    inner.armed = true;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if armed {
            let _ = self.events.send(AgentForwardStatus::Enabling);
        }
        armed
    }

    /// Reports a failure before or during setup and keeps inbound channels rejected.
    pub(crate) fn fail(&self, reason: String, next_step: String) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.armed = false;
        }
        let _ = self
            .events
            .send(AgentForwardStatus::Failed { reason, next_step });
    }

    /// Applies the server's `channel_success` / `channel_failure` reply to `auth-agent-req@openssh.com`.
    pub(crate) fn on_channel_reply(&self, accepted: bool) {
        let status = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.closed || !inner.enabled {
                return;
            }
            if accepted && inner.armed {
                AgentForwardStatus::Ready { agent: inner.kind }
            } else {
                inner.armed = false;
                AgentForwardStatus::Failed {
                    reason: "the server refused SSH agent forwarding".to_owned(),
                    next_step: "Enable AllowAgentForwarding on the server, or disable SSH agent forwarding for this host. The SSH session itself is not affected.".to_owned(),
                }
            }
        };
        let _ = self.events.send(status);
    }

    /// Accepts and bridges an inbound `auth-agent@openssh.com` channel only when authorized.
    pub(crate) async fn open_inbound(
        &self,
        channel: Channel<client::Msg>,
        reply: ChannelOpenHandle,
    ) {
        let authorized_kind = self.inner.lock().ok().and_then(|inner| {
            (!inner.closed && inner.enabled && inner.armed).then_some(inner.kind)
        });
        let Some(kind) = authorized_kind else {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return;
        };
        let client = match connect(kind).await {
            Ok(client) => client,
            Err(error) => {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                let _ = self.events.send(AgentForwardStatus::Failed {
                    reason: error.to_string(),
                    next_step: format!(
                        "{} The SSH session itself is not affected.",
                        error.next_step()
                    ),
                });
                return;
            }
        };
        reply.accept().await;
        let mut local = client.into_inner();
        let mut remote = channel.into_stream();
        let task = tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
            let _ = remote.shutdown().await;
            let _ = local.shutdown().await;
        });
        if let Ok(mut inner) = self.inner.lock() {
            inner.tasks.retain(|handle| !handle.is_finished());
            if inner.closed {
                task.abort();
            } else {
                inner.tasks.push(task);
            }
        }
    }

    /// Stops accepting new agent channels and terminates all active bridge tasks.
    pub(crate) fn close(&self) {
        let tasks = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            inner.closed = true;
            inner.armed = false;
            std::mem::take(&mut inner.tasks)
        };
        for task in tasks {
            task.abort();
        }
    }
}

/// Checks whether the local SSH agent can be reached before requesting forwarding on the server.
pub(crate) async fn prepare_forward(kind: shellune_core::AgentKind) -> Result<(), ConnectError> {
    let _client = connect(kind).await?;
    Ok(())
}

#[cfg(all(test, unix))]
pub(crate) mod test_agent {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use std::sync::{Mutex, MutexGuard, OnceLock};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;
    use tokio::task::JoinHandle;

    /// Serializes tests in this crate that temporarily override `SSH_AUTH_SOCK`.
    pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Temporarily sets or unsets `SSH_AUTH_SOCK`, restoring the prior value on drop.
    pub(crate) struct EnvSockGuard {
        previous: Option<OsString>,
    }

    impl EnvSockGuard {
        pub(crate) fn set(path: &Path) -> Self {
            let previous = std::env::var_os("SSH_AUTH_SOCK");
            // SAFETY: serialized across tests in this process via `env_lock()`.
            unsafe {
                std::env::set_var("SSH_AUTH_SOCK", path);
            }
            Self { previous }
        }
    }

    impl Drop for EnvSockGuard {
        fn drop(&mut self) {
            // SAFETY: serialized across tests in this process via `env_lock()`.
            unsafe {
                match self.previous.as_ref() {
                    Some(value) => std::env::set_var("SSH_AUTH_SOCK", value),
                    None => std::env::remove_var("SSH_AUTH_SOCK"),
                }
            }
        }
    }

    /// Minimal in-process Unix SSH agent answering `REQUEST_IDENTITIES (11)` with one public key.
    pub(crate) struct IdentityMockAgent {
        path: PathBuf,
        task: JoinHandle<()>,
    }

    impl IdentityMockAgent {
        pub(crate) fn start(runtime: &tokio::runtime::Runtime, key: &ssh_key::PublicKey) -> Self {
            let blob = key.to_bytes().expect("encode public key blob");
            let path = unique_sock_path("mock-agent");
            let _ = std::fs::remove_file(&path);
            let listener = runtime.block_on(async { UnixListener::bind(&path).expect("bind uds") });
            let task = runtime.spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let blob = blob.clone();
                    tokio::spawn(async move {
                        let mut len_buf = [0u8; 4];
                        while stream.read_exact(&mut len_buf).await.is_ok() {
                            let len = u32::from_be_bytes(len_buf) as usize;
                            let mut payload = vec![0u8; len];
                            if stream.read_exact(&mut payload).await.is_err() {
                                break;
                            }
                            if payload.first() == Some(&11) {
                                // SSH_AGENT_IDENTITIES_ANSWER (12): count=1, key_blob, comment
                                let comment = b"shellune-test-agent";
                                let mut body = Vec::new();
                                body.push(12u8);
                                body.extend_from_slice(&1u32.to_be_bytes());
                                body.extend_from_slice(&(blob.len() as u32).to_be_bytes());
                                body.extend_from_slice(&blob);
                                body.extend_from_slice(&(comment.len() as u32).to_be_bytes());
                                body.extend_from_slice(comment);
                                let _ = stream.write_all(&(body.len() as u32).to_be_bytes()).await;
                                let _ = stream.write_all(&body).await;
                            } else {
                                // SSH_AGENT_FAILURE (5)
                                let _ = stream.write_all(&[0, 0, 0, 1, 5]).await;
                            }
                        }
                    });
                }
            });
            Self { path, task }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for IdentityMockAgent {
        fn drop(&mut self) {
            self.task.abort();
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn unique_sock_path(prefix: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let short: String = prefix.chars().take(6).collect();
        let name = format!("sh-{short}-{}-{seq}.s", std::process::id());
        // macOS limits sockaddr_un.sun_path to 104 bytes while TMPDIR is often ~50+ bytes.
        let candidate = std::env::temp_dir().join(&name);
        if candidate.as_os_str().len() < 90 {
            candidate
        } else {
            PathBuf::from("/tmp").join(name)
        }
    }
}
