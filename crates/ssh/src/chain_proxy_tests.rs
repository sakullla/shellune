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
use shellune_core::{
    AuthMethod, HostConfig, ProxyConfig, ProxyKind, SecretString, SshSecurityProfile,
};

use super::{
    ChainEvent, ChainRequest, ChainSession, ConnectionProxy, HopAuth, connection_proxy, plan_chain,
};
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
fn a_direct_host_connects_through_each_proxy_kind() {
    let runtime = runtime();
    let target = runtime.block_on(start_server(61));
    for (kind, proxy_kind) in [
        (Kind::Socks5, ProxyKind::Socks5),
        (Kind::Http, ProxyKind::HttpConnect),
    ] {
        let proxy = runtime.block_on(TestProxy::start(kind, Some(("alice", PROXY_PASSWORD))));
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
        match wait(&mut session) {
            End::Connected => {}
            End::Failed(failure) => panic!("{kind:?}: {failure}"),
        }
        session.close();
        let requested = proxy.requested.lock().expect("record").clone();
        assert_eq!(requested.len(), 1, "{kind:?}: {requested:?}");
        assert!(
            requested[0].ends_with(&format!("127.0.0.1:{}", target.port)),
            "{kind:?}: {requested:?}"
        );
    }
}

#[test]
fn a_stopped_proxy_fails_at_the_proxy_connect_stage() {
    let runtime = runtime();
    let target = runtime.block_on(start_server(63));
    let proxy = runtime.block_on(TestProxy::start(Kind::Socks5, None));
    let port = proxy.port;
    proxy.stop();
    std::thread::sleep(Duration::from_millis(50));
    let mut web = host("web", target.port);
    web.set_proxy(Some(proxy_config(ProxyKind::Socks5, port, None)))
        .expect("no ProxyCommand is set");
    let request = ChainRequest::new(
        vec![web.clone()],
        web.id(),
        vec![HopAuth::new(
            web.id(),
            AuthMethod::password("p"),
            target.known.clone(),
        )],
        PtySize::default(),
    );
    let mut session = ChainSession::connect(request);
    let End::Failed(failure) = wait(&mut session) else {
        panic!("a stopped proxy cannot connect");
    };
    let (_, stage) = proxy_error(&failure);
    assert!(matches!(stage, ProxyStage::Connect { .. }), "{stage:?}");
    assert_eq!(failure.hop().map(|hop| hop.host_id), Some(web.id()));
    assert_eq!(
        target.accepted.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the host is never dialled around the proxy"
    );
    session.close();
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

#[test]
fn a_proxy_on_the_target_carries_its_first_jump() {
    let runtime = runtime();
    let bastion_server = runtime.block_on(start_server(71));
    let target_server = runtime.block_on(start_server(73));
    for (kind, proxy_kind) in [
        (Kind::Socks5, ProxyKind::Socks5),
        (Kind::Http, ProxyKind::HttpConnect),
    ] {
        let proxy = runtime.block_on(TestProxy::start(kind, Some(("alice", PROXY_PASSWORD))));
        let bastion = host("bastion", bastion_server.port);
        let mut web = host("web", target_server.port);
        web.set_jumps([bastion.id()]);
        web.set_proxy(Some(proxy_config(proxy_kind, proxy.port, Some("alice"))))
            .expect("no ProxyCommand is set");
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
                )
                .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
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
            "{kind:?}: the proxy carries only the first hop: {requested:?}"
        );
        assert!(
            requested[0].ends_with(&format!("127.0.0.1:{}", bastion_server.port)),
            "{kind:?}: the proxy was asked for the first jump, not the target: {requested:?}"
        );
    }
}

#[test]
fn a_target_proxy_with_a_wrong_password_fails_at_the_first_jump_without_the_password() {
    let runtime = runtime();
    let bastion_server = runtime.block_on(start_server(75));
    let target_server = runtime.block_on(start_server(77));
    let proxy = runtime.block_on(TestProxy::start(
        Kind::Socks5,
        Some(("alice", "the-real-one")),
    ));
    let bastion = host("bastion", bastion_server.port);
    let mut web = host("web", target_server.port);
    web.set_jumps([bastion.id()]);
    web.set_proxy(Some(proxy_config(
        ProxyKind::Socks5,
        proxy.port,
        Some("alice"),
    )))
    .expect("no ProxyCommand is set");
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
            )
            .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
        ],
        PtySize::default(),
    );
    let mut session = ChainSession::connect(request);
    let End::Failed(failure) = wait(&mut session) else {
        panic!("a wrong proxy password cannot connect");
    };
    let (error, stage) = proxy_error(&failure);
    assert_eq!(stage, &ProxyStage::Auth);
    assert_eq!(failure.hop().map(|hop| hop.host_id), Some(bastion.id()));
    let text = format!("{failure} {failure:?} {}", error.next_step());
    assert!(!text.contains(PROXY_PASSWORD), "{text}");
    assert!(!text.contains("the-real-one"), "{text}");
    session.close();
    assert_eq!(
        bastion_server
            .accepted
            .load(std::sync::atomic::Ordering::SeqCst)
            + target_server
                .accepted
                .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing is dialled around the proxy"
    );
}

#[test]
fn the_target_proxy_wins_over_the_first_jump_proxy_and_signs_in_with_the_target_secret() {
    let mut bastion = host("bastion", 22);
    bastion
        .set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, Some("bob"))))
        .expect("no ProxyCommand is set");
    let mut web = host("web", 22);
    web.set_jumps([bastion.id()]);
    web.set_proxy(Some(proxy_config(
        ProxyKind::HttpConnect,
        3128,
        Some("alice"),
    )))
    .expect("no ProxyCommand is set");
    let hosts = [bastion.clone(), web.clone()];
    let planned = plan_chain(
        &hosts,
        web.id(),
        vec![
            HopAuth::new(
                bastion.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            )
            .with_proxy_secret(SecretString::new("bastion-proxy-pass")),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown)
                .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
        ],
        SshSecurityProfile::Modern,
    )
    .expect("a proxy and jumps on the target are one route, not a conflict");
    assert_eq!(planned[0].location.host_id, bastion.id());
    assert_eq!(
        planned[0].proxy.as_ref().map(ProxyConfig::endpoint),
        Some("127.0.0.1:3128".to_owned())
    );
    assert_eq!(
        planned[0].proxy_secret.as_ref().map(SecretString::expose),
        Some(PROXY_PASSWORD)
    );
    assert!(planned[1].proxy.is_none());
    assert!(planned[1].proxy_secret.is_none());
    assert_eq!(
        connection_proxy(&hosts, web.id()),
        ConnectionProxy {
            owner: Some(web.id()),
            first_hop: Some(bastion.id()),
            ignored: vec![bastion.id()],
        }
    );
}

#[test]
fn a_proxy_on_a_middle_jump_is_ignored_and_the_first_hop_is_dialled_directly() {
    let edge = host("edge", 22);
    let mut bastion = host("bastion", 22);
    bastion.set_jumps([edge.id()]);
    bastion
        .set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, None)))
        .expect("no ProxyCommand is set");
    let mut web = host("web", 22);
    web.set_jumps([bastion.id()]);
    let hosts = [edge.clone(), bastion.clone(), web.clone()];
    let planned = plan_chain(
        &hosts,
        web.id(),
        vec![
            HopAuth::new(edge.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
            HopAuth::new(
                bastion.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            ),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
        ],
        SshSecurityProfile::Modern,
    )
    .expect("an ignored proxy does not stop the connection");
    assert_eq!(
        planned
            .iter()
            .map(|hop| hop.location.host_id)
            .collect::<Vec<_>>(),
        vec![edge.id(), bastion.id(), web.id()]
    );
    assert!(planned.iter().all(|hop| hop.proxy.is_none()));
    assert_eq!(
        connection_proxy(&hosts, web.id()),
        ConnectionProxy {
            owner: None,
            first_hop: Some(edge.id()),
            ignored: vec![bastion.id()],
        }
    );
}

#[test]
fn the_same_proxy_on_the_target_and_its_first_jump_is_used_once_and_not_reported() {
    let mut bastion = host("bastion", 22);
    bastion
        .set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, Some("alice"))))
        .expect("no ProxyCommand is set");
    let mut web = host("web", 22);
    web.set_jumps([bastion.id()]);
    web.set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, Some("alice"))))
        .expect("no ProxyCommand is set");
    let hosts = [bastion.clone(), web.clone()];
    let planned = plan_chain(
        &hosts,
        web.id(),
        vec![
            HopAuth::new(
                bastion.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            ),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown)
                .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
        ],
        SshSecurityProfile::Modern,
    )
    .expect("the chain resolves");
    assert_eq!(
        planned[0].proxy.as_ref().map(ProxyConfig::endpoint),
        Some("127.0.0.1:1080".to_owned())
    );
    assert_eq!(
        planned[0].proxy_secret.as_ref().map(SecretString::expose),
        Some(PROXY_PASSWORD)
    );
    assert!(planned[1].proxy.is_none());
    assert_eq!(
        connection_proxy(&hosts, web.id()),
        ConnectionProxy {
            owner: Some(web.id()),
            first_hop: Some(bastion.id()),
            ignored: Vec::new(),
        }
    );
}

#[test]
fn the_target_proxy_wins_end_to_end_when_the_first_jump_names_another() {
    let runtime = runtime();
    let bastion_server = runtime.block_on(start_server(79));
    let target_server = runtime.block_on(start_server(81));
    let target_proxy = runtime.block_on(TestProxy::start(Kind::Http, None));
    let bastion_proxy = runtime.block_on(TestProxy::start(Kind::Socks5, None));
    let mut bastion = host("bastion", bastion_server.port);
    bastion
        .set_proxy(Some(proxy_config(
            ProxyKind::Socks5,
            bastion_proxy.port,
            None,
        )))
        .expect("no ProxyCommand is set");
    let mut web = host("web", target_server.port);
    web.set_jumps([bastion.id()]);
    web.set_proxy(Some(proxy_config(
        ProxyKind::HttpConnect,
        target_proxy.port,
        None,
    )))
    .expect("no ProxyCommand is set");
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
        End::Failed(failure) => panic!("{failure}"),
    }
    session.close();
    let requested = target_proxy.requested.lock().expect("record").clone();
    assert_eq!(requested.len(), 1, "{requested:?}");
    assert!(
        requested[0].ends_with(&format!("127.0.0.1:{}", bastion_server.port)),
        "the target's proxy was asked for the first jump: {requested:?}"
    );
    let other = bastion_proxy.requested.lock().expect("record").clone();
    assert!(
        other.is_empty(),
        "the bastion's own proxy is not used: {other:?}"
    );
}

#[test]
fn a_proxy_on_a_later_jump_is_reported_ignored_and_never_dialled() {
    let first = host("first", 22);
    let mut second = host("second", 22);
    second
        .set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, None)))
        .expect("no ProxyCommand is set");
    let mut web = host("web", 22);
    web.set_jumps([first.id(), second.id()]);
    let hosts = [first.clone(), second.clone(), web.clone()];
    let planned = plan_chain(
        &hosts,
        web.id(),
        vec![
            HopAuth::new(first.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
            HopAuth::new(
                second.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            ),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
        ],
        SshSecurityProfile::Modern,
    )
    .expect("the chain resolves");
    assert!(planned.iter().all(|hop| hop.proxy.is_none()));
    assert_eq!(
        connection_proxy(&hosts, web.id()),
        ConnectionProxy {
            owner: None,
            first_hop: Some(first.id()),
            ignored: vec![second.id()],
        }
    );
}

#[test]
fn a_target_proxy_and_a_first_jump_proxy_command_are_not_dialled() {
    let mut bastion = host("bastion", 22);
    bastion
        .set_proxy_command(Some("nc %h %p"))
        .expect("no proxy is set");
    let mut web = host("web", 22);
    web.set_jumps([bastion.id()]);
    web.set_proxy(Some(proxy_config(ProxyKind::Socks5, 1080, None)))
        .expect("no ProxyCommand is set");
    let error = plan_chain(
        &[bastion.clone(), web.clone()],
        web.id(),
        vec![
            HopAuth::new(
                bastion.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            ),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
        ],
        SshSecurityProfile::Modern,
    )
    .expect_err("two ways out for the first hop is refused");
    let ChainFailure::NotDialed { host_id, message } = error else {
        panic!("expected a pre-dial refusal, got {error:?}");
    };
    assert_eq!(host_id, web.id());
    assert!(message.contains("ProxyCommand"), "{message}");
    assert!(message.contains("Nothing was connected"), "{message}");
}

#[test]
fn the_plan_carries_the_proxy_and_its_secret_only_where_they_were_set() {
    let mut bastion = host("bastion", 22);
    bastion
        .set_proxy(Some(proxy_config(
            ProxyKind::HttpConnect,
            3128,
            Some("alice"),
        )))
        .expect("no ProxyCommand is set");
    let mut web = host("web", 22);
    web.set_jumps([bastion.id()]);
    let planned = plan_chain(
        &[bastion.clone(), web.clone()],
        web.id(),
        vec![
            HopAuth::new(
                bastion.id(),
                AuthMethod::password("p"),
                KnownHostKey::Unknown,
            )
            .with_proxy_secret(SecretString::new(PROXY_PASSWORD)),
            HopAuth::new(web.id(), AuthMethod::password("p"), KnownHostKey::Unknown),
        ],
        SshSecurityProfile::Modern,
    )
    .expect("the chain resolves");
    assert_eq!(
        planned[0].proxy.as_ref().map(ProxyConfig::endpoint),
        Some("127.0.0.1:3128".to_owned())
    );
    assert_eq!(
        planned[0].proxy_secret.as_ref().map(SecretString::expose),
        Some(PROXY_PASSWORD)
    );
    assert!(planned[1].proxy.is_none());
    assert!(planned[1].proxy_secret.is_none());
    let debug = format!("{planned:?}");
    assert!(!debug.contains(PROXY_PASSWORD), "{debug}");
}
