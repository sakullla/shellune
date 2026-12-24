//! Wire-level lifecycle regressions against a local SSH peer, without external sshd.
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use russh::{Channel, ChannelId, Disconnect, server};
use shellune_core::{AuthMethod, ConnectionDefaults, HostConfig, SecretString};

use crate::{
    ChainEvent, ChainRequest, ChainSession, ConnectRequest, HopAuth, KnownHostKey, PtySize,
    RemoteEvent, RemoteSession,
};

struct Peer {
    ready: mpsc::Sender<(server::Handle, ChannelId)>,
    channels: Vec<Channel<server::Msg>>,
}

impl server::Handler for Peer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        self.channels.push(channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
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
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let _ = self.ready.send((session.handle(), channel));
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if data == b"blackhole" {
            // Keep the TCP connection open but stop processing SSH messages, including
            // probes. This distinguishes a dead peer from a healthy idle shell.
            return std::future::pending().await;
        }
        session.data(channel, data.to_vec())
    }
}

enum Client {
    Direct(RemoteSession),
    Chain(ChainSession),
}

impl Client {
    fn drain(&mut self) -> Vec<RemoteEvent> {
        match self {
            Self::Direct(session) => session.drain(),
            Self::Chain(session) => session
                .drain()
                .into_iter()
                .filter_map(|event| match event {
                    ChainEvent::Connected { .. } => Some(RemoteEvent::Connected),
                    ChainEvent::Data(data) => Some(RemoteEvent::Data(data)),
                    ChainEvent::Exited { code } => Some(RemoteEvent::Exited { code }),
                    ChainEvent::Failed(failure) => Some(RemoteEvent::Failed(
                        failure.connect_error().expect("a hop failure").clone(),
                    )),
                    _ => None,
                })
                .collect(),
        }
    }

    fn write(&mut self, data: &[u8]) {
        match self {
            Self::Direct(session) => session.write(data).unwrap(),
            Self::Chain(session) => session.write(data).unwrap(),
        }
    }

    fn wait(&mut self, predicate: impl Fn(&RemoteEvent) -> bool) -> RemoteEvent {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for event in self.drain() {
                if predicate(&event) {
                    return event;
                }
                assert!(
                    !matches!(event, RemoteEvent::Failed(_) | RemoteEvent::Exited { .. }),
                    "unexpected terminal event: {event:?}"
                );
            }
            assert!(Instant::now() < deadline, "SSH event did not arrive");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn each_client(test: impl Fn(&mut Client, &tokio::runtime::Runtime, server::Handle, ChannelId)) {
    for chain in [false, true] {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![key],
            inactivity_timeout: Some(Duration::from_secs(3)),
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready, receiver) = mpsc::channel();
        let task = runtime.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let running = server::run_stream(
                config,
                socket,
                Peer {
                    ready,
                    channels: Vec::new(),
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });
        let policy = ConnectionDefaults::new(1, 2, 10).unwrap().policy();
        let mut client = if chain {
            let host = HostConfig::new("idle-peer", "127.0.0.1", port, "test").unwrap();
            let auth = HopAuth::new(host.id(), AuthMethod::password("test"), known);
            Client::Chain(ChainSession::connect(
                ChainRequest::new(
                    vec![host.clone()],
                    host.id(),
                    vec![auth],
                    PtySize::default(),
                )
                .with_connection_policy(policy),
            ))
        } else {
            Client::Direct(RemoteSession::connect(
                ConnectRequest::new(
                    "127.0.0.1",
                    port,
                    "test",
                    AuthMethod::password("test"),
                    PtySize::default(),
                    known,
                )
                .with_connection_policy(policy),
            ))
        };
        client.wait(|event| matches!(event, RemoteEvent::Connected));
        let (handle, channel) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        test(&mut client, &runtime, handle, channel);
        drop(client);
        task.abort();
    }
}

#[test]
fn healthy_idle_sessions_survive_multiple_keepalive_intervals() {
    each_client(|client, _, _, _| {
        // Longer than both the peer's idle limit and the client's missed-probe limit.
        std::thread::sleep(Duration::from_secs(5));
        for event in client.drain() {
            assert!(
                !matches!(event, RemoteEvent::Failed(_) | RemoteEvent::Exited { .. }),
                "{event:?}"
            );
        }
        client.write(b"still alive");
        client.wait(|event| matches!(event, RemoteEvent::Data(data) if data == b"still alive"));
    });
}

#[test]
fn server_disconnect_keeps_the_reason() {
    each_client(|client, runtime, handle, _| {
        runtime
            .block_on(handle.disconnect(
                Disconnect::ByApplication,
                "idle policy expired".to_owned(),
                "en".to_owned(),
            ))
            .unwrap();
        let event = client.wait(|event| matches!(event, RemoteEvent::Failed(_)));
        let RemoteEvent::Failed(error) = event else {
            unreachable!()
        };
        assert!(error.to_string().contains("idle policy expired"), "{error}");
    });
}

#[test]
fn an_unresponsive_peer_reports_keepalive_timeout() {
    each_client(|client, _, _, _| {
        client.write(b"blackhole");
        let event = client.wait(|event| matches!(event, RemoteEvent::Failed(_)));
        let RemoteEvent::Failed(error) = event else {
            unreachable!()
        };
        assert!(
            error.to_string().to_lowercase().contains("keepalive"),
            "{error}"
        );
    });
}

/// A peer that takes no password and one public key only, which is what a
/// managed key has to prove itself against: a session that connects signed with
/// exactly that key, from memory, and nothing else.
struct KeyPeer {
    expected: russh::keys::PublicKey,
}

impl server::Handler for KeyPeer {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        Ok(server::Auth::reject())
    }

    async fn auth_publickey(
        &mut self,
        _: &str,
        key: &russh::keys::PublicKey,
    ) -> Result<server::Auth, Self::Error> {
        Ok(if *key == self.expected {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        drop(channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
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
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())
    }
}

#[test]
fn a_managed_key_authenticates_from_memory_and_nothing_else_does() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let key = crate::keys::generate(crate::keys::ManagedKeyKind::Ed25519).expect("a key generates");
    let public = crate::keys::public_data(&key).expect("public material");
    // The PEM a session is handed: the whole private key, in memory, with no
    // file behind it.
    let pem = crate::keys::export_private_key(&key, None).expect("a plain export");
    let config = Arc::new(server::Config {
        keys: vec![key.clone()],
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected = key.public_key().clone();
    let handle = runtime.handle().clone();
    let task = runtime.spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let config = config.clone();
            let expected = expected.clone();
            handle.spawn(async move {
                let running = server::run_stream(
                    config,
                    socket,
                    KeyPeer {
                        expected: expected.clone(),
                    },
                )
                .await
                .unwrap();
                let _ = running.await;
            });
        }
    });
    let connect = |auth: AuthMethod| {
        RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port,
            "vault-user",
            auth,
            PtySize::default(),
            KnownHostKey::Trusted {
                fingerprint: public.fingerprint.clone(),
            },
        ))
    };
    fn wait(session: &mut RemoteSession, predicate: impl Fn(&RemoteEvent) -> bool) -> RemoteEvent {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for event in session.drain() {
                if predicate(&event) {
                    return event;
                }
            }
            assert!(Instant::now() < deadline, "SSH event did not arrive");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // The managed key itself: parsed in memory, accepted, and the shell answers.
    let mut session = connect(AuthMethod::managed_key(pem));
    wait(&mut session, |event| {
        matches!(event, RemoteEvent::Connected)
    });
    session.write(b"hello-from-memory").unwrap();
    wait(&mut session, |event| {
        matches!(
            &event,
            RemoteEvent::Data(data) if data == b"hello-from-memory"
        )
    });
    session.close();

    // A different managed key is refused by the server, which is the proof the
    // first connection really authenticated with its key.
    let other =
        crate::keys::generate(crate::keys::ManagedKeyKind::Ed25519).expect("another key generates");
    let other_pem = crate::keys::export_private_key(&other, None).expect("a plain export");
    let mut refused = connect(AuthMethod::managed_key(other_pem));
    match wait(&mut refused, |event| {
        matches!(event, RemoteEvent::Failed(_))
    }) {
        RemoteEvent::Failed(error) => assert_eq!(error, crate::error::ConnectError::AuthRejected),
        other => panic!("a key the server does not know must be rejected, got {other:?}"),
    }
    refused.close();

    // Text that is not a key fails before the network is blamed, and the error
    // repeats none of what was handed over.
    let mut garbage = connect(AuthMethod::managed_key(SecretString::new(
        "certainly not a private key",
    )));
    match wait(&mut garbage, |event| {
        matches!(event, RemoteEvent::Failed(_))
    }) {
        RemoteEvent::Failed(error) => {
            assert!(
                matches!(error, crate::error::ConnectError::KeyInvalid { .. }),
                "not a key is a key problem, got {error}"
            );
            assert!(
                !error.to_string().contains("certainly not a private key"),
                "an error must never repeat what was handed over: {error}"
            );
        }
        other => panic!("not a key must fail the attempt, got {other:?}"),
    }
    garbage.close();

    task.abort();
}

#[test]
fn eof_does_not_close_the_session_before_exit_status() {
    each_client(|client, runtime, handle, channel| {
        runtime.block_on(handle.eof(channel)).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        for event in client.drain() {
            assert!(
                !matches!(event, RemoteEvent::Failed(_) | RemoteEvent::Exited { .. }),
                "EOF is only a half-close: {event:?}"
            );
        }
        runtime.block_on(async {
            handle.exit_status_request(channel, 42).await.unwrap();
            handle.close(channel).await.unwrap();
        });
        let event = client.wait(|event| matches!(event, RemoteEvent::Exited { .. }));
        assert!(
            matches!(event, RemoteEvent::Exited { code: Some(42) }),
            "{event:?}"
        );
    });
}

#[test]
fn shell_request_queue_isolates_channels_per_channel_id() {
    use crate::session::{ShellRequest, ShellRequestQueue};

    let queue = ShellRequestQueue::new();
    queue.begin_shell(10);
    queue.begin_shell(20);
    queue.push(10, ShellRequest::Pty);
    queue.push(20, ShellRequest::Pty);
    queue.push(10, ShellRequest::AgentForward);
    queue.push(20, ShellRequest::Shell);
    queue.push(10, ShellRequest::Shell);

    assert_eq!(queue.pop_for(20), Some(ShellRequest::Pty));
    assert_eq!(queue.pop_for(10), Some(ShellRequest::Pty));
    assert_eq!(queue.pop_for(10), Some(ShellRequest::AgentForward));
    assert_eq!(queue.pop_for(20), Some(ShellRequest::Shell));
    assert_eq!(queue.pop_for(20), None);
    assert_eq!(queue.pop_for(10), Some(ShellRequest::Shell));
    queue.finish_channel(10);
    queue.finish_channel(20);
    assert_eq!(queue.pop_for(10), None);
}

#[test]
fn security_profile_kex_telemetry_and_strict_pq_enforcement() {
    use shellune_core::SshSecurityProfile;
    use std::borrow::Cow;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 1. Default server supporting ML-KEM hybrid KEX: Modern negotiates PQ KEX on both
    //    RemoteSession and ChainSession and populates NegotiatedSecurity via kex_done.
    let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[11; 32]));
    let known = KnownHostKey::Trusted {
        fingerprint: key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string(),
    };
    let pq_config = Arc::new(server::Config {
        keys: vec![key.clone()],
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let pq_port = listener.local_addr().unwrap().port();
    let pq_task = runtime.spawn(async move {
        for _ in 0..2 {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let config = Arc::clone(&pq_config);
            let (ready, _rx) = mpsc::channel();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(
                    config,
                    socket,
                    Peer {
                        ready,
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

    // Direct RemoteSession
    let mut direct = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            pq_port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            known.clone(),
        )
        .with_security_profile(SshSecurityProfile::Modern),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in direct.drain() {
            match event {
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("Modern PQ direct failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let sec = direct
        .negotiated_security()
        .expect("kex_done populates NegotiatedSecurity");
    assert_eq!(sec.kex, "mlkem768x25519-sha256");
    assert!(sec.post_quantum_kex);
    assert_eq!(sec.host_key_algorithm, "ssh-ed25519");
    assert_eq!(sec.auth_method.as_deref(), Some("password"));
    assert!(
        sec.warnings.is_empty(),
        "unexpected warnings: {:?}",
        sec.warnings
    );
    direct.close();

    // Chained ChainSession
    let host = HostConfig::new("pq-target", "127.0.0.1", pq_port, "alice").unwrap();
    let mut chain = ChainSession::connect(
        ChainRequest::new(
            vec![host.clone()],
            host.id(),
            vec![HopAuth::new(
                host.id(),
                AuthMethod::password("secret"),
                known.clone(),
            )],
            PtySize::default(),
        )
        .with_security_profile(SshSecurityProfile::Modern),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in chain.drain() {
            match event {
                ChainEvent::Connected { .. } => connected = true,
                ChainEvent::Failed(err) => panic!("Modern PQ chain failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let hops = chain.negotiated_security();
    assert_eq!(hops.len(), 1);
    assert_eq!(hops[0].kex, "mlkem768x25519-sha256");
    assert!(hops[0].post_quantum_kex);
    assert_eq!(hops[0].auth_method.as_deref(), Some("password"));
    chain.close();
    pq_task.abort();

    // 2. Classical-only server (curve25519-sha256 only, no ML-KEM):
    //    StrictPostQuantum must refuse with StrictPostQuantumRequired, while Modern
    //    connects and emits a non-PQ warning.
    let mut classical_pref = russh::Preferred::DEFAULT;
    classical_pref.kex = Cow::Borrowed(&[
        russh::kex::CURVE25519,
        russh::kex::EXTENSION_SUPPORT_AS_SERVER,
        russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ]);
    let classical_config = Arc::new(server::Config {
        keys: vec![key],
        preferred: classical_pref,
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let classical_port = listener.local_addr().unwrap().port();
    let classical_task = runtime.spawn(async move {
        for _ in 0..2 {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let config = Arc::clone(&classical_config);
            let (ready, _rx) = mpsc::channel();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(
                    config,
                    socket,
                    Peer {
                        ready,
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

    let mut strict = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            classical_port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            known.clone(),
        )
        .with_security_profile(SshSecurityProfile::StrictPostQuantum),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let strict_err = loop {
        if let Some(err) = strict.drain().into_iter().find_map(|e| match e {
            RemoteEvent::Failed(err) => Some(err),
            RemoteEvent::Connected => {
                panic!("StrictPostQuantum must not accept classical-only KEX")
            }
            _ => None,
        }) {
            break err;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(
            strict_err,
            crate::ConnectError::StrictPostQuantumRequired { .. }
        ),
        "expected StrictPostQuantumRequired, got {strict_err:?}"
    );
    strict.close();

    let mut modern_fallback = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            classical_port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            known,
        )
        .with_security_profile(SshSecurityProfile::Modern),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in modern_fallback.drain() {
            match event {
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("Modern classical fallback failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let sec = modern_fallback.negotiated_security().expect("telemetry");
    assert_eq!(sec.kex, "curve25519-sha256");
    assert!(!sec.post_quantum_kex);
    assert!(sec.has_warnings());
    modern_fallback.close();
    classical_task.abort();
}

#[test]
fn multi_algorithm_known_host_keys_prompt_additional_and_block_changed() {
    use crate::{KnownHostEntry, KnownHostKeys};

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[19; 32]));
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = runtime.spawn(async move {
        for _ in 0..2 {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let config = Arc::clone(&config);
            let (ready, _rx) = mpsc::channel();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(
                    config,
                    socket,
                    Peer {
                        ready,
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

    // 1. AdditionalAlgorithm: host trusts ecdsa-sha2-nistp256, server presents ssh-ed25519.
    //    Handshake must prompt (not block as HostKeyChanged) and connect when accepted.
    let ecdsa_fp = shellune_core::sha256_fingerprint(&[4u8; 32]).unwrap();
    let additional_known =
        KnownHostKeys::from_entries(vec![KnownHostEntry::new("ecdsa-sha2-nistp256", &ecdsa_fp)]);
    let mut session = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            KnownHostKey::Unknown,
        )
        .with_known_keys(additional_known),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut prompted = false;
    loop {
        let mut connected = false;
        for event in session.drain() {
            match event {
                RemoteEvent::HostKeyPrompt(prompt) => {
                    assert_eq!(prompt.algorithm(), "ssh-ed25519");
                    assert!(prompt.presented.randomart().is_some());
                    prompted = true;
                    assert!(session.answer_host_key(true));
                }
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("unexpected failure: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        prompted,
        "additional algorithm must prompt for confirmation"
    );
    session.close();

    // 2. Changed: host trusts a different ssh-ed25519 fingerprint -> strict HostKeyChanged block.
    let wrong_ed_fp = shellune_core::sha256_fingerprint(&[5u8; 32]).unwrap();
    let changed_known =
        KnownHostKeys::from_entries(vec![KnownHostEntry::new("ssh-ed25519", &wrong_ed_fp)]);
    let mut blocked = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("secret"),
            PtySize::default(),
            KnownHostKey::Unknown,
        )
        .with_known_keys(changed_known),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let err = loop {
        if let Some(err) = blocked.drain().into_iter().find_map(|e| match e {
            RemoteEvent::Failed(err) => Some(err),
            RemoteEvent::HostKeyPrompt(_) => panic!("same-algorithm change must not prompt"),
            RemoteEvent::Connected => panic!("same-algorithm change must not connect"),
            _ => None,
        }) {
            break err;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(err, crate::ConnectError::HostKeyChanged { ref stored, .. } if stored == &wrong_ed_fp),
        "expected HostKeyChanged, got {err:?}"
    );
    blocked.close();
    task.abort();
}

#[test]
fn auto_auth_probes_managed_and_preferred_keys_and_pqc_rejection_is_redacted() {
    struct KeyOnlyPeer {
        allowed: ssh_key::PublicKey,
        channels: Vec<Channel<server::Msg>>,
    }

    impl server::Handler for KeyOnlyPeer {
        type Error = russh::Error;

        async fn auth_publickey(
            &mut self,
            _: &str,
            key: &ssh_key::PublicKey,
        ) -> Result<server::Auth, Self::Error> {
            if key.key_data() == self.allowed.key_data() {
                Ok(server::Auth::Accept)
            } else {
                Ok(server::Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
            Ok(server::Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            self.channels.push(channel);
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: ChannelId,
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
            channel: ChannelId,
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
    let host_key =
        ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[23; 32]));
    let known = KnownHostKey::Trusted {
        fingerprint: host_key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string(),
    };
    let client_key = crate::keys::generate(crate::ManagedKeyKind::Ed25519).unwrap();
    let client_pem = crate::keys::export_private_key(&client_key, None).unwrap();
    let allowed = client_key.public_key().clone();
    let temp_key_path = std::env::temp_dir().join(format!(
        "shellune-auto-preferred-{}.key",
        std::process::id()
    ));
    std::fs::write(&temp_key_path, client_pem.expose()).unwrap();

    let config = Arc::new(server::Config {
        keys: vec![host_key],
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let server_task = runtime.spawn(async move {
        for _ in 0..3 {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let config = Arc::clone(&config);
            let allowed = allowed.clone();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(
                    config,
                    socket,
                    KeyOnlyPeer {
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

    // 1. Auto with configured managed key succeeds without password.
    let auto_managed = AuthMethod::auto(None, Vec::new(), Some(SecretString::new("wrong-pass")))
        .with_managed_keys(vec![SecretString::new(client_pem.expose())]);
    let mut s1 = RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        port,
        "alice",
        auto_managed,
        PtySize::default(),
        known.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in s1.drain() {
            match event {
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("Auto managed_key failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        s1.negotiated_security()
            .and_then(|s| s.auth_method)
            .as_deref(),
        Some("publickey (ssh-ed25519)")
    );
    s1.close();

    // 2. Auto with preferred_keys identity file succeeds.
    let auto_preferred = AuthMethod::auto(None, Vec::new(), Some(SecretString::new("wrong-pass")))
        .with_preferred_keys(vec![temp_key_path.to_string_lossy().into_owned()]);
    let mut s2 = RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        port,
        "alice",
        auto_preferred,
        PtySize::default(),
        known.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in s2.drain() {
            match event {
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("Auto preferred_key failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    s2.close();

    // 3. Explicit post-quantum hybrid key rejected by server lacking OpenSSH 10.6+
    //    returns clear redacted PostQuantumKeyRejected diagnostic (no silent downgrade).
    let pq_key = crate::keys::generate(crate::ManagedKeyKind::MlDsa44Ed25519).unwrap();
    let pq_pem = crate::keys::export_private_key(&pq_key, None).unwrap();
    let mut s3 = RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        port,
        "alice",
        AuthMethod::managed_key(pq_pem),
        PtySize::default(),
        known,
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let err = loop {
        if let Some(err) = s3.drain().into_iter().find_map(|e| match e {
            RemoteEvent::Failed(err) => Some(err),
            RemoteEvent::Connected => panic!("server does not authorize PQ key"),
            _ => None,
        }) {
            break err;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        err,
        crate::ConnectError::PostQuantumKeyRejected {
            algorithm: crate::ALG_MLDSA44_ED25519.to_owned(),
        }
    );
    assert!(err.to_string().contains("OpenSSH 10.6+"));
    assert!(err.next_step().contains("Ed25519"));
    s3.close();

    let _ = std::fs::remove_file(&temp_key_path);
    server_task.abort();
}

#[test]
fn shared_ssh_transport_multiplexes_shells_and_survives_primary_close() {
    for use_chain in [false, true] {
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
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ready, _rx) = mpsc::channel();
        let task = runtime.spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let running = server::run_stream(
                config,
                socket,
                Peer {
                    ready,
                    channels: Vec::new(),
                },
            )
            .await
            .unwrap();
            let _ = running.await;
        });

        let mut primary = if use_chain {
            let host = HostConfig::new("mux-peer", "127.0.0.1", port, "test").unwrap();
            let auth = HopAuth::new(host.id(), AuthMethod::password("test"), known);
            Client::Chain(ChainSession::connect(ChainRequest::new(
                vec![host.clone()],
                host.id(),
                vec![auth],
                PtySize::default(),
            )))
        } else {
            Client::Direct(RemoteSession::connect(ConnectRequest::new(
                "127.0.0.1",
                port,
                "test",
                AuthMethod::password("test"),
                PtySize::default(),
                known,
            )))
        };
        primary.wait(|event| matches!(event, RemoteEvent::Connected));

        let mut shell2 = match &primary {
            Client::Direct(s) => s.open_additional_shell(PtySize::new(100, 30), None),
            Client::Chain(s) => s.open_additional_shell(PtySize::new(100, 30), None),
        }
        .expect("open sibling shell");

        let wait_shell = |shell: &mut crate::ShellSession, pred: fn(&RemoteEvent) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                for event in shell.drain() {
                    if pred(&event) {
                        return event;
                    }
                    assert!(
                        !matches!(event, RemoteEvent::Failed(_)),
                        "sibling shell failed: {event:?}"
                    );
                }
                assert!(Instant::now() < deadline, "sibling shell event timeout");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_shell(&mut shell2, |e| matches!(e, RemoteEvent::Connected));

        // Both shells work concurrently with independent echo streams.
        primary.write(b"from-pane-1");
        shell2.write(b"from-pane-2").unwrap();
        primary.wait(|e| matches!(e, RemoteEvent::Data(d) if d == b"from-pane-1"));
        wait_shell(
            &mut shell2,
            |e| matches!(e, RemoteEvent::Data(d) if d == b"from-pane-2"),
        );

        // Closing the primary shell MUST NOT disconnect sibling shell2.
        drop(primary);
        shell2.write(b"alive-after-primary-closed").unwrap();
        wait_shell(
            &mut shell2,
            |e| matches!(e, RemoteEvent::Data(d) if d == b"alive-after-primary-closed"),
        );
        assert!(!shell2.negotiated_security().is_empty());

        // Splitting again from shell2's SharedSshTransport also succeeds.
        let mut shell3 = shell2
            .shared_transport()
            .expect("shared transport")
            .open_additional_shell(PtySize::new(80, 24), None)
            .expect("open third shell");
        wait_shell(&mut shell3, |e| matches!(e, RemoteEvent::Connected));
        shell3.write(b"third-pane-live").unwrap();
        wait_shell(
            &mut shell3,
            |e| matches!(e, RemoteEvent::Data(d) if d == b"third-pane-live"),
        );

        // Closing shell2 keeps shell3 alive.
        shell2.close();
        shell3.write(b"third-pane-still-live").unwrap();
        wait_shell(
            &mut shell3,
            |e| matches!(e, RemoteEvent::Data(d) if d == b"third-pane-still-live"),
        );

        // Closing the final shell tears down cleanly.
        shell3.close();
        task.abort();
    }
}

#[test]
fn sftp_file_ops_and_transfer_pause_resume_against_real_sftp_server() {
    use crate::{FileOpRequest, FileOpResponse, TransferCommand, TransferRequest};
    use shellune_core::{TransferDirection, TransferId, TransferProtocol, TransferUpdate};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let sftp_bin = [
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/libexec/sftp-server",
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).exists());
    let Some(sftp_bin) = sftp_bin else {
        // Environment without OpenSSH sftp-server binary; unit tests still cover state logic.
        return;
    };

    struct SftpPeer {
        sftp_bin: &'static str,
        channels: std::collections::HashMap<ChannelId, tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    }

    impl server::Handler for SftpPeer {
        type Error = russh::Error;

        async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
            Ok(server::Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            name: &str,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if name != "sftp" {
                return session.channel_failure(channel);
            }
            let mut child = tokio::process::Command::new(self.sftp_bin)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(russh::Error::IO)?;
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let (in_tx, mut in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
            self.channels.insert(channel, in_tx);
            let handle = session.handle();
            tokio::spawn(async move {
                while let Some(chunk) = in_rx.recv().await {
                    if stdin.write_all(&chunk).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
                let _ = stdin.shutdown().await;
            });
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                let mut sent_since_pace = 0usize;
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if handle.data(channel, buf[..n].to_vec()).await.is_err() {
                                break;
                            }
                            // Pace large server-to-client transfers so PROGRESS_INTERVAL (80ms)
                            // reliably fires mid-download before EOF on fast runners.
                            sent_since_pace += n;
                            if sent_since_pace >= 256 * 1024 {
                                sent_since_pace = 0;
                                tokio::time::sleep(Duration::from_millis(12)).await;
                            }
                        }
                    }
                }
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
                let _ = child.kill().await;
            });
            session.channel_success(channel)
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if let Some(tx) = self.channels.get(&channel) {
                let _ = tx.send(data.to_vec());
            }
            Ok(())
        }

        async fn channel_eof(
            &mut self,
            channel: ChannelId,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            Ok(())
        }

        async fn channel_close(
            &mut self,
            channel: ChannelId,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            Ok(())
        }
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let key = ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[37; 32]));
    let known = KnownHostKey::Trusted {
        fingerprint: key
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string(),
    };
    let config = Arc::new(server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = runtime.spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let running = server::run_stream(
            config,
            socket,
            SftpPeer {
                sftp_bin,
                channels: std::collections::HashMap::new(),
            },
        )
        .await
        .unwrap();
        let _ = running.await;
    });

    let work_dir =
        std::env::temp_dir().join(format!("shellune-sftp-ops-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();
    let remote_dir = work_dir.join("remote");
    let local_dir = work_dir.join("local");
    std::fs::create_dir_all(&remote_dir).unwrap();
    std::fs::create_dir_all(&local_dir).unwrap();

    let mut session = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            port,
            "alice",
            AuthMethod::password("test"),
            PtySize::default(),
            known,
        )
        .without_shell(),
    );
    let mut files = session.take_file_link().expect("file link");
    let mut transfers = session.take_transfer_link().expect("transfer link");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut connected = false;
        for event in session.drain() {
            match event {
                RemoteEvent::Connected => connected = true,
                RemoteEvent::Failed(err) => panic!("sftp test session failed: {err}"),
                _ => {}
            }
        }
        if connected {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    let wait_op = |files: &mut crate::FileLink| -> FileOpResponse {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(resp) = files.drain_ops().into_iter().next() {
                return resp;
            }
            assert!(Instant::now() < deadline, "file op response timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // 1. CreateEmptyFile creates a new file and refuses duplicates.
    let remote_dir_str = remote_dir.to_string_lossy().into_owned();
    assert!(files.send_op(FileOpRequest::CreateEmptyFile {
        request: 1,
        directory: remote_dir_str.clone(),
        name: "notes.txt".to_owned(),
    }));
    let created = wait_op(&mut files);
    let remote_notes = format!("{remote_dir_str}/notes.txt");
    assert_eq!(
        created,
        FileOpResponse::EmptyFileCreated {
            request: 1,
            path: remote_notes.clone(),
        }
    );
    assert_eq!(std::fs::read(&remote_notes).unwrap(), b"");

    // Duplicate create is refused with AlreadyExists.
    assert!(files.send_op(FileOpRequest::CreateEmptyFile {
        request: 2,
        directory: remote_dir_str.clone(),
        name: "notes.txt".to_owned(),
    }));
    assert!(matches!(
        wait_op(&mut files),
        FileOpResponse::Failed {
            request: 2,
            failure: shellune_core::BrowseFailure::AlreadyExists { .. },
        }
    ));

    // 2. DownloadToTemp + UploadFromTemp with conflict detection + force override.
    std::fs::write(&remote_notes, b"initial-content").unwrap();
    let local_temp = local_dir.join("notes-edit.tmp");
    assert!(files.send_op(FileOpRequest::DownloadToTemp {
        request: 3,
        remote_path: remote_notes.clone(),
        local_temp_path: local_temp.clone(),
        max_bytes: Some(1024 * 1024),
    }));
    let FileOpResponse::DownloadedToTemp { meta, .. } = wait_op(&mut files) else {
        panic!("expected DownloadedToTemp");
    };
    assert_eq!(meta.size, 15);
    assert_eq!(std::fs::read(&local_temp).unwrap(), b"initial-content");

    // Normal upload succeeds when remote is unchanged.
    std::fs::write(&local_temp, b"edited-v1").unwrap();
    assert!(files.send_op(FileOpRequest::UploadFromTemp {
        request: 4,
        local_temp_path: local_temp.clone(),
        remote_path: remote_notes.clone(),
        expected: meta.clone(),
        force: false,
    }));
    let FileOpResponse::UploadedFromTemp {
        meta: updated_meta, ..
    } = wait_op(&mut files)
    else {
        panic!("expected UploadedFromTemp");
    };
    assert_eq!(std::fs::read(&remote_notes).unwrap(), b"edited-v1");

    // External remote change triggers Conflict without overwriting remote file.
    std::fs::write(&remote_notes, b"concurrent-server-edit-longer").unwrap();
    std::fs::write(&local_temp, b"local-stale-edit").unwrap();
    assert!(files.send_op(FileOpRequest::UploadFromTemp {
        request: 5,
        local_temp_path: local_temp.clone(),
        remote_path: remote_notes.clone(),
        expected: updated_meta.clone(),
        force: false,
    }));
    assert!(matches!(
        wait_op(&mut files),
        FileOpResponse::Conflict { request: 5, .. }
    ));
    assert_eq!(
        std::fs::read(&remote_notes).unwrap(),
        b"concurrent-server-edit-longer",
        "conflict must preserve remote contents"
    );

    // Force upload overwrites after explicit user confirmation.
    assert!(files.send_op(FileOpRequest::UploadFromTemp {
        request: 6,
        local_temp_path: local_temp.clone(),
        remote_path: remote_notes.clone(),
        expected: updated_meta,
        force: true,
    }));
    assert!(matches!(
        wait_op(&mut files),
        FileOpResponse::UploadedFromTemp { request: 6, .. }
    ));
    assert_eq!(std::fs::read(&remote_notes).unwrap(), b"local-stale-edit");

    // 3. TransferCommand::Pause and TransferCommand::Resume backed by ResumeHint.
    let payload: Vec<u8> = (0..(2 * 1024 * 1024))
        .map(|i| ((i * 31 + 7) % 251) as u8)
        .collect();
    let local_src = local_dir.join("upload-2mb.bin");
    std::fs::write(&local_src, &payload).unwrap();
    let remote_dst = format!("{remote_dir_str}/upload-2mb.bin");
    let upload_id = TransferId::new();
    assert!(transfers.send(TransferCommand::Start(TransferRequest {
        transfer: upload_id,
        direction: TransferDirection::Upload,
        source: local_src.to_string_lossy().into_owned(),
        destination: remote_dst.clone(),
        resume: None,
        protocol: TransferProtocol::Sftp,
        recursive: false,
    })));
    // Issue Pause immediately after Start (or mid-stream) and wait for Paused or Completed.
    let mut paused_hint = None;
    let mut completed_early = false;
    let mut sent_pause = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        for event in transfers.drain() {
            if event.transfer != upload_id {
                continue;
            }
            match event.update {
                TransferUpdate::Started | TransferUpdate::Progress { .. } if !sent_pause => {
                    sent_pause = true;
                    assert!(transfers.send(TransferCommand::Pause {
                        transfer: upload_id
                    }));
                }
                TransferUpdate::Paused { resume, .. } => {
                    paused_hint = Some(resume);
                    break;
                }
                TransferUpdate::Completed { bytes } => {
                    assert_eq!(bytes, payload.len() as u64);
                    completed_early = true;
                    break;
                }
                TransferUpdate::Failed { failure, .. } => panic!("upload failed: {failure}"),
                _ => {}
            }
        }
        if paused_hint.is_some() || completed_early {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for pause");
        std::thread::sleep(Duration::from_millis(2));
    }
    if paused_hint.is_some() {
        assert!(transfers.send(TransferCommand::Resume {
            transfer: upload_id
        }));
        let mut saw_resumed = false;
        let mut completed_bytes = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            for event in transfers.drain() {
                if event.transfer != upload_id {
                    continue;
                }
                match event.update {
                    TransferUpdate::Resumed => saw_resumed = true,
                    TransferUpdate::Completed { bytes } => {
                        completed_bytes = Some(bytes);
                        break;
                    }
                    TransferUpdate::Failed { failure, .. } => {
                        panic!("resumed upload failed: {failure}");
                    }
                    _ => {}
                }
            }
            if completed_bytes.is_some() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for resume completion"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(saw_resumed, "expected TransferUpdate::Resumed");
        assert_eq!(completed_bytes, Some(payload.len() as u64));
    }
    assert_eq!(std::fs::read(&remote_dst).unwrap(), payload);

    // Also verify Pause -> Resume on Download with a 4 MiB paced payload, pausing after
    // bytes have already been transferred so Pause persists a non-zero ResumeHint
    // checkpoint and Resume continues from that verified offset.
    let big_payload: Vec<u8> = (0..(4 * 1024 * 1024))
        .map(|i| ((i * 17 + 3) % 251) as u8)
        .collect();
    let remote_big = format!("{remote_dir_str}/download-4mb.bin");
    std::fs::write(&remote_big, &big_payload).unwrap();
    let local_dst = local_dir.join("download-4mb.bin");
    let download_id = TransferId::new();
    assert!(transfers.send(TransferCommand::Start(TransferRequest {
        transfer: download_id,
        direction: TransferDirection::Download,
        source: remote_big,
        destination: local_dst.to_string_lossy().into_owned(),
        resume: None,
        protocol: TransferProtocol::Sftp,
        recursive: false,
    })));
    let mut sent_dl_pause = false;
    let mut paused_offset = None;
    let mut paused_resume_hint = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        for event in transfers.drain() {
            if event.transfer != download_id {
                continue;
            }
            match event.update {
                TransferUpdate::Progress { transferred, .. }
                    if transferred > 0 && !sent_dl_pause =>
                {
                    sent_dl_pause = true;
                    assert!(transfers.send(TransferCommand::Pause {
                        transfer: download_id
                    }));
                }
                TransferUpdate::Paused {
                    transferred,
                    resume,
                    ..
                } => {
                    paused_offset = Some(transferred);
                    paused_resume_hint = resume;
                    break;
                }
                TransferUpdate::Completed { bytes } => {
                    panic!("download completed ({bytes} bytes) before pause fired");
                }
                TransferUpdate::Failed { failure, .. } => panic!("download failed: {failure}"),
                _ => {}
            }
        }
        if paused_offset.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "download did not pause");
        std::thread::sleep(Duration::from_millis(2));
    }
    let hint = paused_resume_hint.expect("mid-transfer pause must persist a ResumeHint");
    assert!(
        hint.offset > 0 && hint.offset < big_payload.len() as u64,
        "expected partial checkpoint offset, got {hint:?}"
    );
    assert!(transfers.send(TransferCommand::Resume {
        transfer: download_id
    }));
    let mut saw_resumed = false;
    let mut done_bytes = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        for event in transfers.drain() {
            if event.transfer != download_id {
                continue;
            }
            match event.update {
                TransferUpdate::Resumed => saw_resumed = true,
                TransferUpdate::Completed { bytes } => {
                    done_bytes = Some(bytes);
                    break;
                }
                TransferUpdate::Failed { failure, .. } => {
                    panic!("resumed download failed: {failure}");
                }
                _ => {}
            }
        }
        if done_bytes.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "resumed download timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_resumed);
    assert_eq!(done_bytes, Some(big_payload.len() as u64));
    assert_eq!(std::fs::read(&local_dst).unwrap(), big_payload);

    session.close();
    task.abort();
    let _ = std::fs::remove_dir_all(&work_dir);
}

#[test]
fn shared_ssh_transport_survives_dropping_streaming_primary_with_clone_or_queued_shell() {
    use crate::{FileOpRequest, FileOpResponse};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let sftp_bin = [
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        "/usr/libexec/sftp-server",
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).exists());

    struct StreamingMuxPeer {
        sftp_bin: Option<&'static str>,
        primary_started: Arc<AtomicBool>,
        sftp_channels:
            std::collections::HashMap<ChannelId, tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
        echo_channels: std::collections::HashSet<ChannelId>,
        channels: Vec<Channel<server::Msg>>,
    }

    impl server::Handler for StreamingMuxPeer {
        type Error = russh::Error;

        async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
            Ok(server::Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            self.channels.push(channel);
            Ok(())
        }

        async fn pty_request(
            &mut self,
            channel: ChannelId,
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
            channel: ChannelId,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            if !self.primary_started.swap(true, Ordering::SeqCst) {
                // Continuously stream output on the primary shell so dropping the
                // primary session races against in-flight events.data() sends.
                let handle = session.handle();
                tokio::spawn(async move {
                    let chunk = vec![b'X'; 4096];
                    for _ in 0..400 {
                        if handle.data(channel, chunk.clone()).await.is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                });
            } else {
                self.echo_channels.insert(channel);
            }
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            name: &str,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            let Some(sftp_bin) = self.sftp_bin else {
                return session.channel_failure(channel);
            };
            if name != "sftp" {
                return session.channel_failure(channel);
            }
            let mut child = tokio::process::Command::new(sftp_bin)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(russh::Error::IO)?;
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let (in_tx, mut in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
            self.sftp_channels.insert(channel, in_tx);
            let handle = session.handle();
            tokio::spawn(async move {
                while let Some(chunk) = in_rx.recv().await {
                    if stdin.write_all(&chunk).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
                let _ = stdin.shutdown().await;
            });
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                let mut sent_since_pace = 0usize;
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if handle.data(channel, buf[..n].to_vec()).await.is_err() {
                                break;
                            }
                            // Pace large server-to-client transfers so PROGRESS_INTERVAL (80ms)
                            // reliably fires mid-download before EOF on fast runners.
                            sent_since_pace += n;
                            if sent_since_pace >= 256 * 1024 {
                                sent_since_pace = 0;
                                tokio::time::sleep(Duration::from_millis(12)).await;
                            }
                        }
                    }
                }
                let _ = handle.eof(channel).await;
                let _ = handle.close(channel).await;
                let _ = child.kill().await;
            });
            session.channel_success(channel)
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if let Some(tx) = self.sftp_channels.get(&channel) {
                let _ = tx.send(data.to_vec());
            } else if self.echo_channels.contains(&channel) {
                session.data(channel, data.to_vec())?;
            }
            Ok(())
        }

        async fn channel_eof(
            &mut self,
            channel: ChannelId,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.sftp_channels.remove(&channel);
            self.echo_channels.remove(&channel);
            Ok(())
        }

        async fn channel_close(
            &mut self,
            channel: ChannelId,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            self.sftp_channels.remove(&channel);
            self.echo_channels.remove(&channel);
            Ok(())
        }
    }

    let wait_shell = |shell: &mut crate::ShellSession, pred: fn(&RemoteEvent) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for event in shell.drain() {
                if pred(&event) {
                    return event;
                }
                assert!(
                    !matches!(event, RemoteEvent::Failed(_)),
                    "sibling shell failed: {event:?}"
                );
            }
            assert!(Instant::now() < deadline, "sibling shell event timeout");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let work_dir = std::env::temp_dir().join(format!(
        "shellune-streaming-primary-drop-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    for use_chain in [false, true] {
        for scenario in [
            "clone_only_zero_extra_shells",
            "immediate_queued_open_shell",
        ] {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap();
            let key =
                ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[41; 32]));
            let known = KnownHostKey::Trusted {
                fingerprint: key
                    .public_key()
                    .fingerprint(ssh_key::HashAlg::Sha256)
                    .to_string(),
            };
            let config = Arc::new(server::Config {
                keys: vec![key],
                ..Default::default()
            });
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let task = runtime.spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let running = server::run_stream(
                    config,
                    socket,
                    StreamingMuxPeer {
                        sftp_bin,
                        primary_started: Arc::new(AtomicBool::new(false)),
                        sftp_channels: std::collections::HashMap::new(),
                        echo_channels: std::collections::HashSet::new(),
                        channels: Vec::new(),
                    },
                )
                .await
                .unwrap();
                let _ = running.await;
            });

            let mut primary = if use_chain {
                let host = HostConfig::new("stream-peer", "127.0.0.1", port, "test").unwrap();
                let auth = HopAuth::new(host.id(), AuthMethod::password("test"), known);
                Client::Chain(ChainSession::connect(ChainRequest::new(
                    vec![host.clone()],
                    host.id(),
                    vec![auth],
                    PtySize::default(),
                )))
            } else {
                Client::Direct(RemoteSession::connect(ConnectRequest::new(
                    "127.0.0.1",
                    port,
                    "test",
                    AuthMethod::password("test"),
                    PtySize::default(),
                    known,
                )))
            };
            primary.wait(|event| matches!(event, RemoteEvent::Connected));
            // Wait until the primary shell is actively streaming output.
            primary.wait(|event| matches!(event, RemoteEvent::Data(d) if !d.is_empty()));

            if scenario == "clone_only_zero_extra_shells" {
                let transport = match &primary {
                    Client::Direct(s) => s.shared_transport(),
                    Client::Chain(s) => s.shared_transport(),
                }
                .expect("shared transport");
                let mut files = match &mut primary {
                    Client::Direct(s) => s.take_file_link(),
                    Client::Chain(s) => s.take_file_link(),
                }
                .expect("file link");
                assert_eq!(transport.active_additional_shells(), 0);

                // Drop the streaming primary session while holding only the SharedSshTransport
                // clone (0 active extra shells).
                drop(primary);
                std::thread::sleep(Duration::from_millis(80));
                assert!(
                    transport.is_alive(),
                    "use_chain={use_chain}: shared transport must stay alive with 1 clone holder"
                );

                // Verify SFTP still works over the surviving shared transport.
                if sftp_bin.is_some() {
                    let filename = format!("alive-chain-{use_chain}.txt");
                    let dir_str = work_dir.to_string_lossy().into_owned();
                    assert!(files.send_op(FileOpRequest::CreateEmptyFile {
                        request: 1,
                        directory: dir_str.clone(),
                        name: filename.clone(),
                    }));
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let resp = loop {
                        if let Some(resp) = files.drain_ops().into_iter().next() {
                            break resp;
                        }
                        assert!(
                            Instant::now() < deadline,
                            "SFTP op timed out after primary drop"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    };
                    assert_eq!(
                        resp,
                        FileOpResponse::EmptyFileCreated {
                            request: 1,
                            path: format!("{dir_str}/{filename}"),
                        }
                    );
                }

                // Opening a new shell later over the surviving transport must also succeed.
                let mut shell2 = transport
                    .open_additional_shell(PtySize::new(90, 30), None)
                    .expect("open shell after streaming primary drop");
                wait_shell(&mut shell2, |e| matches!(e, RemoteEvent::Connected));
                shell2.write(b"after-streaming-primary-drop").unwrap();
                wait_shell(
                    &mut shell2,
                    |e| matches!(e, RemoteEvent::Data(d) if d == b"after-streaming-primary-drop"),
                );
                shell2.close();
                drop(transport);
            } else {
                // Call open_additional_shell() and IMMEDIATELY drop the streaming primary
                // before the queued Command::OpenShell has incremented active_extra_shells.
                let mut shell2 = match &primary {
                    Client::Direct(s) => s.open_additional_shell(PtySize::new(90, 30), None),
                    Client::Chain(s) => s.open_additional_shell(PtySize::new(90, 30), None),
                }
                .expect("queue additional shell");
                drop(primary);

                wait_shell(&mut shell2, |e| matches!(e, RemoteEvent::Connected));
                shell2.write(b"queued-shell-survived").unwrap();
                wait_shell(
                    &mut shell2,
                    |e| matches!(e, RemoteEvent::Data(d) if d == b"queued-shell-survived"),
                );
                assert!(shell2.shared_transport().expect("transport").is_alive());
                shell2.close();
            }

            task.abort();
        }
    }

    let _ = std::fs::remove_dir_all(&work_dir);
}
