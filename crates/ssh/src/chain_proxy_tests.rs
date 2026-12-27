//! A jump chain whose first hop is dialled through a proxy (R5).
//!
//! The SSH servers are in-process russh servers, the same kind the other chain tests
//! use, and the proxies are the in-process SOCKS5 and HTTP CONNECT test proxies. So
//! every case runs on every machine: a direct connection through each proxy kind, a
//! stopped proxy, a wrong proxy password, "proxy, then jump, then target" whether the
//! proxy is set on the target or on its first jump, and which proxy a chain uses.

use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::server;
use shellune_core::{AuthMethod, HostConfig, ProxyConfig, ProxyKind, SecretString};

use super::{ChainEvent, ChainRequest, ChainSession, HopAuth};
use crate::error::{ChainFailure, ConnectError, ProxyStage};
use crate::hostkey::KnownHostKey;
use crate::proxy::test_proxy::{Kind, TestProxy};
use crate::session::PtySize;

const PROXY_PASSWORD: &str = "pr0xy-s3cret-hunter2";

/// An SSH server that accepts any password, opens a shell, and relays direct-tcpip
/// channels so it can stand in front of another hop.
struct Peer {
    channels: Vec<russh::Channel<server::Msg>>,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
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

    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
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
        Ok(())
    }
}

/// A running in-process SSH server and the trust record that matches it.
struct Server {
    port: u16,
    known: KnownHostKey,
    accepted: Arc<std::sync::atomic::AtomicUsize>,
}

async fn start_server(seed: u8) -> Server {
    let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]));
    let known = KnownHostKey::Trusted {
        fingerprint: key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string(),
    };
    let config = Arc::new(server::Config {
        keys: vec![key],
        inactivity_timeout: Some(Duration::from_secs(10)),
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind server");
    let port = listener.local_addr().expect("server address").port();
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let config = Arc::clone(&config);
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(
                    config,
                    socket,
                    Peer {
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
    Server {
        port,
        known,
        accepted,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
}

fn host(name: &str, port: u16) -> HostConfig {
    HostConfig::new(name, "127.0.0.1", port, "deploy").expect("valid host")
}

fn proxy_config(kind: ProxyKind, port: u16, user: Option<&str>) -> ProxyConfig {
    let config = ProxyConfig::new(kind, "127.0.0.1", u32::from(port)).expect("valid proxy");
    match user {
        Some(user) => config.with_sign_in(user, None).expect("valid user"),
        None => config,
    }
}

enum End {
    Connected,
    Failed(ChainFailure),
}

/// Waits for the chain to connect or fail, on a plain thread so the runtime keeps
/// serving the in-process servers.
fn wait(session: &mut ChainSession) -> End {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        for event in session.drain() {
            match event {
                ChainEvent::Connected { .. } => return End::Connected,
                ChainEvent::Failed(failure) => return End::Failed(failure),
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "the chain neither connected nor failed"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn proxy_error(failure: &ChainFailure) -> (&ConnectError, &ProxyStage) {
    let error = failure
        .connect_error()
        .unwrap_or_else(|| panic!("expected a hop failure, got {failure:?}"));
    let stage = error
        .proxy_stage()
        .unwrap_or_else(|| panic!("expected a proxy failure, got {error:?}"));
    (error, stage)
}

#[test]
fn a_wrong_proxy_password_fails_at_the_proxy_auth_stage_without_the_password() {
    let runtime = runtime();
    let target = runtime.block_on(start_server(65));
    for (kind, proxy_kind) in [
        (Kind::Socks5, ProxyKind::Socks5),
        (Kind::Http, ProxyKind::HttpConnect),
    ] {
        let proxy = runtime.block_on(TestProxy::start(kind, Some(("alice", "the-real-one"))));
        let mut web = host("web", target.port);
        web.set_proxy(Some(proxy_config(proxy_kind, proxy.port, Some("alice"))))
            .expect("no ProxyCommand is set");
        let request = ChainRequest::new(
            vec![web.clone()],
            web.id(),
            vec![
                HopAuth::new(web.id(), AuthMethod::password("p"), target.known.clone())
                    .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
            ],
            PtySize::default(),
        );
        let mut session = ChainSession::connect(request);
        let End::Failed(failure) = wait(&mut session) else {
            panic!("{kind:?}: a wrong proxy password cannot connect");
        };
        let (error, stage) = proxy_error(&failure);
        assert_eq!(stage, &ProxyStage::Auth, "{kind:?}");
        assert!(
            !error.is_sign_in(),
            "the host's own sign-in was never tried"
        );
        let text = format!(
            "{failure} {failure:?} {} {:?}",
            error.next_step(),
            failure.session_failure()
        );
        assert!(!text.contains(PROXY_PASSWORD), "{text}");
        assert!(!text.contains("the-real-one"), "{text}");
        assert!(text.contains("proxy"), "{text}");
        session.close();
    }
    assert_eq!(
        target.accepted.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the host is never dialled when the proxy refuses the sign-in"
    );
}

#[test]
fn the_chain_runs_proxy_then_jump_then_target() {
    let runtime = runtime();
    let bastion_server = runtime.block_on(start_server(67));
    let target_server = runtime.block_on(start_server(69));
    for (kind, proxy_kind) in [
        (Kind::Socks5, ProxyKind::Socks5),
        (Kind::Http, ProxyKind::HttpConnect),
    ] {
        let proxy = runtime.block_on(TestProxy::start(kind, None));
        let mut bastion = host("bastion", bastion_server.port);
        bastion
            .set_proxy(Some(proxy_config(proxy_kind, proxy.port, None)))
            .expect("no ProxyCommand is set");
        let mut web = host("web", target_server.port);
        web.set_jumps([bastion.id()]);
        let request = ChainRequest::new(
            vec![bastion.clone(), web.clone()],
            web.id(),
            vec![
                HopAuth::new(
                    bastion.id(),
                    AuthMethod::password("p1"),
                    bastion_server.known.clone(),
                ),
                HopAuth::new(
                    web.id(),
                    AuthMethod::password("p2"),
                    target_server.known.clone(),
                ),
            ],
            PtySize::default(),
        );
        let mut session = ChainSession::connect(request);
        match wait(&mut session) {
            End::Connected => {}
            End::Failed(failure) => panic!("{kind:?}: {failure}"),
        }
        session.close();
        let requested = proxy.requested.lock().expect("record").clone();
        assert_eq!(
            requested.len(),
            1,
            "{kind:?}: only the first hop goes through the proxy: {requested:?}"
        );
        assert!(
            requested[0].ends_with(&format!("127.0.0.1:{}", bastion_server.port)),
            "{kind:?}: the proxy was asked for the bastion, not the target: {requested:?}"
        );
    }
}
