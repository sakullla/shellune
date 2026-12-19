//! A real SSH connection to a local peer. No received command is passed to a shell.
use super::*;
use russh::{Channel, ChannelId, server};
use shellune_core::{AuthMethod, BatchTask, ConnectionDefaults, HostConfig};
use std::sync::atomic::AtomicUsize;

struct Peer {
    generation: usize,
    auth: Arc<AtomicUsize>,
    channels: Vec<Channel<server::Msg>>,
}

impl server::Handler for Peer {
    type Error = russh::Error;
    async fn auth_password(&mut self, _: &str, _: &str) -> Result<server::Auth, Self::Error> {
        self.auth.fetch_add(1, Ordering::SeqCst);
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
    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        if data == READ_BOOT.as_bytes() {
            session.data(
                channel,
                Uuid::from_u128(self.generation as u128 + 1)
                    .to_string()
                    .into_bytes(),
            )?;
            session.exit_status_request(channel, 0)?;
        } else {
            assert_eq!(self.generation, 0);
            assert_eq!(data, MaintenanceStep::Reboot.command().as_bytes());
            // Simulate a reboot disconnect without an exit status.
        }
        session.close(channel)
    }
}

#[test]
fn reconnect_authenticates_only_after_confirming_the_rotated_key() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let host = HostConfig::new(
        "node",
        "127.0.0.1",
        listener.local_addr().unwrap().port(),
        "test",
    )
    .unwrap();
    let key =
        |seed| ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]));
    let fingerprint = |seed| {
        key(seed)
            .public_key()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string()
    };
    let auth = Arc::new(AtomicUsize::new(0));
    let count = auth.clone();
    runtime.spawn(async move {
        for generation in 0..3 {
            let (socket, _) = listener.accept().await.unwrap();
            let config = Arc::new(server::Config {
                keys: vec![key(if generation == 0 { 1 } else { 2 })],
                ..Default::default()
            });
            let peer = Peer {
                generation,
                auth: count.clone(),
                channels: Vec::new(),
            };
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(config, socket, peer).await {
                    let _ = running.await;
                }
            });
        }
    });
    let target = BatchTarget::snapshot(&host, ConnectionDefaults::default()).unwrap();
    let task = BatchTask::new(
        vec![BatchStep::maintenance(MaintenanceStep::Reboot)],
        vec![target],
        1,
    )
    .unwrap();
    // The production route provider rebuilds the route on every attempt.
    struct Reusable(Box<dyn Fn() -> HostRoute + Send + Sync>);
    impl RouteSource for Reusable {
        fn take_route(&self, _: &BatchTarget) -> Result<HostRoute, String> {
            Ok((self.0)())
        }
    }
    let source = Reusable(Box::new(move || HostRoute::Chain {
        hosts: vec![host.clone()],
        target: host.id(),
        auth: vec![HopAuth::new(
            host.id(),
            AuthMethod::password("test"),
            KnownHostKey::Trusted {
                fingerprint: key(1)
                    .public_key()
                    .fingerprint(ssh_key::HashAlg::Sha256)
                    .to_string(),
            },
        )],
    }));
    let mut runner = BatchRunner::start(
        task.confirm(1).unwrap(),
        Arc::new(SshTransports::new(Arc::new(source))),
        RunnerOptions::default(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut reviewed = false;
    loop {
        for event in runner.drain() {
            match event.kind() {
                BatchEventKind::TrustPending {
                    host,
                    label,
                    previous,
                    fingerprint: current,
                    ..
                } => {
                    assert!(!reviewed);
                    assert_eq!(previous.as_ref(), Some(&fingerprint(1)));
                    assert_eq!(current, &fingerprint(2));
                    assert_eq!(auth.load(Ordering::SeqCst), 1);
                    assert!(runner.confirm_changed_key(*host, label, current));
                    reviewed = true;
                }
                BatchEventKind::HostFinished { state, detail, .. } => {
                    assert_eq!(*state, HostState::Succeeded, "{detail:?}")
                }
                BatchEventKind::RunState { state } if state.is_finished() => {
                    assert_eq!(*state, RunState::Completed);
                    assert!(reviewed);
                    assert_eq!(auth.load(Ordering::SeqCst), 2);
                    return;
                }
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out, reviewed = {reviewed}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
