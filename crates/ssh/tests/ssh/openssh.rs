//! The SSH terminal against a real OpenSSH server (R3, R4, R6, R8).
//!
//! Every test here talks to /usr/sbin/sshd, not to a stand-in: a real TCP handshake,
//! the real protocol, real password and public key authentication, a real pseudo
//! terminal with a real shell on the other side. The server is disposable and is
//! started by scripts/ssh-test-server.sh, so the machine's own sshd, its host keys
//! and its authorized_keys files are never touched.
//!
//! How the server is provided differs by host, and the difference is printed rather
//! than hidden:
//!
//! * on Windows the tests start OpenSSH inside WSL (Debian) themselves;
//! * anywhere else, or when WSL cannot be started, a test prints why it cannot run
//!   and returns, so a run without a controllable server never claims SSH support
//!   was verified.
//!
//! scripts/ssh-integration.sh does the same thing from outside Cargo and keeps the
//! output as evidence.

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use shellune_core::AuthMethod;
use shellune_ssh::keys::{export_private_key, generate_with_comment, public_data};
use shellune_ssh::testserver::Harness;
use shellune_ssh::{
    ConnectError, ConnectRequest, DeployKeyError, KnownHostKey, ManagedKeyKind, PtySize,
    RemoteEvent, RemoteSession, deploy_public_key, verify_deployed_key_direct,
};
use shellune_storage::{HostKey, HostTrust, TrustVerdict};

use crate::fixture;

/// How long any single wait may take.
const PATIENCE: Duration = Duration::from_secs(45);

/// The server the whole file shares, started once.
fn shared() -> &'static Result<Harness, fixture::Unavailable> {
    static SERVER: OnceLock<Result<Harness, fixture::Unavailable>> = OnceLock::new();
    SERVER.get_or_init(|| fixture::server("shared"))
}

/// What to do when this host cannot run the server.
fn skip(what: &str) -> bool {
    let Err(reason) = shared() else {
        return false;
    };
    fixture::not_run(what, reason);
    true
}

fn connect(server: &Harness, auth: AuthMethod, known: KnownHostKey) -> RemoteSession {
    RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        server.port(),
        server.user(),
        auth,
        PtySize::new(100, 30),
        known,
    ))
}

/// The password attempt every test starts from.
fn password(server: &Harness) -> AuthMethod {
    AuthMethod::password(server.password())
}

/// Waits until one event decides the outcome, returning that event.
fn wait_for_outcome(session: &mut RemoteSession) -> RemoteEvent {
    let deadline = Instant::now() + PATIENCE;
    loop {
        for event in session.drain() {
            match event {
                RemoteEvent::HostKeyPrompt(_)
                | RemoteEvent::AuthChallenge(_)
                | RemoteEvent::Connected
                | RemoteEvent::Failed(_) => {
                    return event;
                }
                // A session without X11 or agent forwarding reports no bridge status;
                // dedicated tests verify those events explicitly.
                RemoteEvent::Data(_)
                | RemoteEvent::Exited { .. }
                | RemoteEvent::X11(_)
                | RemoteEvent::AgentForward(_)
                | RemoteEvent::Platform(_) => {}
            }
        }
        if Instant::now() > deadline {
            panic!("the connection attempt neither connected nor failed in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_changed_server_identity_is_blocked_and_the_recorded_one_is_kept() {
    if skip("changed host identity") {
        return;
    }
    // A server of its own, because this test changes that server's identity.
    static OWN: OnceLock<Result<Mutex<Harness>, fixture::Unavailable>> = OnceLock::new();
    let server = OWN.get_or_init(|| fixture::server("changed").map(Mutex::new));
    let server = match server {
        Ok(server) => server,
        Err(reason) => panic!("the second disposable server could not be started: {reason}"),
    };
    let mut server = server.lock().unwrap_or_else(|error| error.into_inner());

    let first = server.host_key_fingerprint();
    let mut trust = HostTrust::new();
    let accepted = HostKey::new("ssh-ed25519", first.clone(), "accepted-public-key")
        .expect("a comparable identity");
    trust
        .accept("127.0.0.1", server.port(), &accepted, 1_700_000_000)
        .expect("the identity is accepted first");

    // The server swaps its host key, which is what a rebuilt machine or a man in the
    // middle looks like from here.
    server.rotate().expect("the server restarts with a new key");
    let second = server.host_key_fingerprint();
    assert_ne!(first, second, "the harness really changed the host key");

    let verdict = trust.verdict("127.0.0.1", server.port(), &accepted);
    assert_eq!(
        verdict,
        TrustVerdict::Trusted,
        "the stored record still says the old identity is trusted"
    );

    let known = KnownHostKey::Changed {
        algorithm: "ssh-ed25519".to_owned(),
        fingerprint: first.clone(),
    };
    let mut session = connect(&server, password(&server), known);
    match wait_for_outcome(&mut session) {
        RemoteEvent::Failed(ConnectError::HostKeyChanged {
            stored, presented, ..
        }) => {
            assert_eq!(
                stored, first,
                "the failure names the identity that was trusted"
            );
            assert_eq!(
                presented.fingerprint, second,
                "and the identity the server presents now"
            );
        }
        other => panic!("a changed identity must end the attempt, got {other:?}"),
    }

    // The record cannot be replaced by accepting the new identity.
    let changed = HostKey::new("ssh-ed25519", second.clone(), "presented-public-key")
        .expect("a comparable identity");
    assert!(
        trust
            .accept("127.0.0.1", server.port(), &changed, 1_700_000_100)
            .is_err(),
        "a different identity must not overwrite the accepted one"
    );
    let stored = trust
        .entry("127.0.0.1", server.port())
        .expect("the old record is still there");
    assert_eq!(stored.fingerprint(), first, "the old fingerprint survives");

    if let Ok(shared_server) = shared() {
        verify_deploy_public_key_against_real_openssh(shared_server);
    }
}

/// Verifies `deploy_public_key` end-to-end against the real disposable OpenSSH server:
/// first deploy, `0700`/`0600` modes, idempotent rerun, passwordless key login, and
/// failure protection when `~/.ssh` is read-only (R6).
fn verify_deploy_public_key_against_real_openssh(server: &Harness) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime for deploy_public_key integration test");

    let known = KnownHostKey::Trusted {
        fingerprint: server.host_key_fingerprint(),
    };
    let mut session = RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            server.port(),
            server.user(),
            password(server),
            PtySize::new(100, 30),
            known.clone(),
        )
        .without_shell(),
    );
    match wait_for_outcome(&mut session) {
        RemoteEvent::Connected => {}
        other => panic!("password login for deploy test failed: {other:?}"),
    }
    let transport = session
        .shared_transport()
        .expect("connected session provides SharedSshTransport");

    let key = generate_with_comment(ManagedKeyKind::Ed25519, "shellune-openssh-deploy")
        .expect("generate ed25519 key");
    let public = public_data(&key).expect("public key data");
    let pem = export_private_key(&key, None).expect("export private key");
    let cancel = AtomicBool::new(false);

    // 1. First deploy appends the key and ensures 0700 / 0600 modes.
    let first = runtime
        .block_on(deploy_public_key(
            &transport,
            &public.authorized_key,
            &cancel,
        ))
        .expect("first deploy against OpenSSH succeeds");
    assert!(
        first.is_deployed(),
        "first deploy must write the key: {first:?}"
    );

    let modes = server
        .as_user("stat -c '%a' ~/.ssh ~/.ssh/authorized_keys")
        .expect("stat ~/.ssh and authorized_keys");
    let mode_lines: Vec<&str> = modes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(
        mode_lines,
        vec!["700", "600"],
        "modes must be 0700 and 0600"
    );

    let after_first = server
        .as_user("cat ~/.ssh/authorized_keys")
        .expect("read authorized_keys after first deploy");

    // 2. Idempotent rerun reports AlreadyPresent without duplicating the key.
    let second = runtime
        .block_on(deploy_public_key(
            &transport,
            &public.authorized_key,
            &cancel,
        ))
        .expect("second deploy against OpenSSH succeeds");
    assert!(
        second.is_already_present(),
        "second deploy must be idempotent: {second:?}"
    );
    let after_second = server
        .as_user("cat ~/.ssh/authorized_keys")
        .expect("read authorized_keys after second deploy");
    assert_eq!(
        after_first, after_second,
        "idempotent rerun must not modify authorized_keys"
    );

    // 3. Passwordless login with the newly deployed key succeeds against real sshd.
    let verified = runtime.block_on(verify_deployed_key_direct(
        ConnectRequest::new(
            "127.0.0.1",
            server.port(),
            server.user(),
            AuthMethod::managed_key(pem),
            PtySize::new(100, 30),
            known,
        ),
        &cancel,
    ));
    assert!(
        verified.is_ok(),
        "deployed key must authenticate cleanly against sshd: {verified:?}"
    );

    // 4. Read-only ~/.ssh denies deployment without corrupting authorized_keys.
    let extra_key = generate_with_comment(ManagedKeyKind::Ed25519, "shellune-openssh-denied")
        .expect("generate second key");
    let extra_pub = public_data(&extra_key).expect("second key public data");
    server
        .as_user("chmod 500 ~/.ssh")
        .expect("make ~/.ssh read-only");
    let denied = runtime.block_on(deploy_public_key(
        &transport,
        &extra_pub.authorized_key,
        &cancel,
    ));
    let mode_after_denied = server
        .as_user("stat -c '%a' ~/.ssh")
        .expect("stat ~/.ssh after denied deploy");
    let _ = server.as_user("chmod 700 ~/.ssh");
    assert_eq!(
        mode_after_denied.trim(),
        "500",
        "failed deploy must not silently widen ~/.ssh from 0500"
    );
    assert!(
        matches!(
            denied,
            Err(DeployKeyError::PermissionDenied { .. } | DeployKeyError::ReadOnlyFilesystem { .. })
        ),
        "chmod 500 ~/.ssh must fail with PermissionDenied/ReadOnlyFilesystem, got {denied:?}"
    );
    let after_denied = server
        .as_user("cat ~/.ssh/authorized_keys")
        .expect("read authorized_keys after denied deploy");
    assert_eq!(
        after_first, after_denied,
        "failed deploy must leave authorized_keys untouched"
    );

    session.close();
}
