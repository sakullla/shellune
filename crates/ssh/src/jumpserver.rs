//! An in-process SSH jump host for the tests (R6).
//!
//! Some tests need only a hop to go through: an SSH server that signs a client in and
//! opens the `direct-tcpip` channels it asks for, to a TCP service on this machine.
//! The disposable OpenSSH server in [`crate::testserver`] can do that too, but it
//! needs WSL or a Unix host; this one is a russh server on its own runtime, so a test
//! that uses it runs on every machine.
//!
//! It is not a stand-in for the shell, the PTY or the authentication of a real server:
//! it accepts any password and opens no shell. The tests that verify those keep using
//! the real server.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::server;
use tokio::task::JoinHandle;

use crate::hostkey::KnownHostKey;

/// The tasks one server runs for its clients: their connections and channels.
type Tasks = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// A running in-process SSH jump host.
///
/// Stopping it, or dropping it, ends every connection it holds.
pub struct JumpServer {
    port: u16,
    fingerprint: String,
    runtime: Option<tokio::runtime::Runtime>,
    accept: Option<JoinHandle<()>>,
    tasks: Tasks,
    requests: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for JumpServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JumpServer")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl JumpServer {
    /// Starts a server on a free loopback port.
    ///
    /// # Errors
    ///
    /// Returns the reason the runtime or the listener could not be created.
    pub fn start() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        // A host key of its own for every server, so a trust record of one server
        // never matches another.
        let mut seed = [0u8; 32];
        seed[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        seed[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&seed));
        let fingerprint = key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        let config = Arc::new(server::Config {
            keys: vec![key],
            inactivity_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        });
        let listener =
            runtime.block_on(async { tokio::net::TcpListener::bind("127.0.0.1:0").await })?;
        let port = listener.local_addr()?.port();
        let tasks: Tasks = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let accept_tasks = Arc::clone(&tasks);
        let accept_requests = Arc::clone(&requests);
        let accept = runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = Arc::clone(&config);
                let peer = Peer {
                    tasks: Arc::clone(&accept_tasks),
                    requests: Arc::clone(&accept_requests),
                };
                // The server runs on one end of a pipe and the socket is copied to the
                // other, so cutting a connection is aborting that copy: the client sees
                // its socket close and the server sees its stream end, as when a
                // network fails. russh runs the session on a task of its own, which an
                // abort of the task awaiting it would not stop.
                let (outer, inner) = tokio::io::duplex(64 * 1024);
                let wire = tokio::spawn(async move {
                    let mut socket = socket;
                    let mut outer = outer;
                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut outer).await;
                });
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, inner, peer).await {
                        let _ = running.await;
                    }
                });
                if let Ok(mut tasks) = accept_tasks.lock() {
                    tasks.retain(|task| !task.is_finished());
                    tasks.push(wire);
                }
            }
        });
        Ok(Self {
            port,
            fingerprint,
            runtime: Some(runtime),
            accept: Some(accept),
            tasks,
            requests,
        })
    }

    /// The address it listens on.
    #[must_use]
    pub fn host(&self) -> &'static str {
        "127.0.0.1"
    }

    /// The port it listens on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The SHA-256 fingerprint of its host key.
    #[must_use]
    pub fn host_key_fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    /// The trust record that matches its host key.
    #[must_use]
    pub fn known(&self) -> KnownHostKey {
        KnownHostKey::Trusted {
            fingerprint: self.fingerprint.clone(),
        }
    }

    /// Every `direct-tcpip` target a client asked for, as `host:port`, in order.
    #[must_use]
    pub fn direct_tcpip_requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .map(|requests| requests.clone())
            .unwrap_or_default()
    }

    /// Cuts every connection it holds, as a failing network would; it keeps
    /// accepting new ones.
    pub fn drop_connections(&self) {
        let tasks = self
            .tasks
            .lock()
            .map(|mut tasks| std::mem::take(&mut *tasks))
            .unwrap_or_default();
        for task in tasks {
            task.abort();
        }
    }

    /// Stops listening and ends every connection. Idempotent.
    pub fn stop(&mut self) {
        if let Some(accept) = self.accept.take() {
            accept.abort();
        }
        self.drop_connections();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl Drop for JumpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One client's side of the server: any password is accepted, and a `direct-tcpip`
/// channel is relayed to the TCP service it names.
struct Peer {
    tasks: Tasks,
    requests: Arc<Mutex<Vec<String>>>,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<server::Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _: &str,
        _: u32,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(format!("{host_to_connect}:{port_to_connect}"));
        }
        let Ok(port) = u16::try_from(port_to_connect) else {
            reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        let Ok(mut upstream) = tokio::net::TcpStream::connect((host_to_connect, port)).await else {
            reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };
        reply.accept().await;
        let mut stream = channel.into_stream();
        let task = tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await;
        });
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.push(task);
        }
        Ok(())
    }
}
