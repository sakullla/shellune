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

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use shellune_core::{AuthMethod, SecretString, TerminalMode};
use shellune_ssh::keys::{self, ManagedKeyError, ManagedKeyKind};
use shellune_ssh::testserver::{Harness, KEY_PASSPHRASE};
use shellune_ssh::{
    ConnectError, ConnectRequest, KnownHostKey, PtySize, RemoteEvent, RemoteSession,
};
use shellune_storage::{HostKey, HostTrust, TrustStore, TrustVerdict};
use shellune_terminal::core::SearchOptions;
use shellune_terminal::{BlockStatus, TermMode, TerminalCore};

/// Starting the disposable server: bounded retries, and every attempt's reason when none of
/// them worked. One module, so every SSH file reads these starts the same way.
#[path = "support/fixture.rs"]
mod fixture;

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
    eprintln!(
        "SKIPPED {what}: {reason}, so no SSH behaviour is verified here and none is claimed."
    );
    true
}

fn trusted(fingerprint: &str) -> KnownHostKey {
    KnownHostKey::Trusted {
        fingerprint: fingerprint.to_owned(),
    }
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

/// Waits until the output contains a phrase, returning everything received.
fn wait_for_output(session: &mut RemoteSession, needle: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    let mut output = Vec::new();
    loop {
        for event in session.drain() {
            match event {
                RemoteEvent::Data(bytes) => output.extend_from_slice(&bytes),
                RemoteEvent::Failed(error) => {
                    panic!("the session failed while waiting for output: {error}")
                }
                RemoteEvent::Exited { code } => {
                    panic!(
                        "the remote shell exited ({code:?}) before it printed the expected text; \
                         received {:?}",
                        String::from_utf8_lossy(&output)
                    )
                }
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&output).into_owned();
        if text.contains(needle) {
            return text;
        }
        if Instant::now() > deadline {
            panic!("the remote shell never printed {needle:?}; received {text:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A trust store of this test process's own.
fn scratch_trust(name: &str) -> TrustStore {
    let root = shared()
        .as_ref()
        .ok()
        .map(|server| server.dir().join("trust").join(name))
        .unwrap_or_else(|| std::env::temp_dir().join("shellune-ssh-trust").join(name));
    let _ = std::fs::remove_dir_all(&root);
    TrustStore::at(root)
}

#[test]
fn an_unknown_server_identity_is_shown_with_its_algorithm_and_fingerprint() {
    if skip("unknown host identity") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let expected = server.host_key_fingerprint();

    let mut session = connect(server, password(server), KnownHostKey::Unknown);
    let outcome = wait_for_outcome(&mut session);
    let RemoteEvent::HostKeyPrompt(prompt) = outcome else {
        panic!("an unknown identity must be asked about, got {outcome:?}");
    };
    assert_eq!(prompt.port, server.port());
    assert_eq!(
        prompt.algorithm(),
        "ssh-ed25519",
        "the dialog names the algorithm the server presented"
    );
    assert_eq!(
        prompt.fingerprint(),
        expected,
        "the dialog shows the fingerprint ssh-keygen prints for that host key"
    );

    // Refusing must end the attempt: no session may appear behind a rejected host.
    assert!(session.answer_host_key(false), "the refusal is delivered");
    let outcome = wait_for_outcome(&mut session);
    match outcome {
        RemoteEvent::Failed(ConnectError::HostKeyRejected { presented }) => {
            assert_eq!(presented.fingerprint, expected);
        }
        other => panic!("a refused identity must fail the attempt, got {other:?}"),
    }

    let store = scratch_trust("rejected");
    assert!(
        store.load().expect("first run").is_empty(),
        "nothing may be stored when the user refuses"
    );
    assert!(
        !store.path().exists(),
        "a refusal must not write a trust file"
    );
}

/// The password attempt with a deadline a test can outlast.
///
/// The production deadline is twenty seconds, which no test should spend waiting: the
/// same code runs with a much shorter one, so a decision that took longer than the
/// deadline proves what the deadline covers.
fn impatient(server: &Harness, known: KnownHostKey, timeout: Duration) -> RemoteSession {
    RemoteSession::connect(
        ConnectRequest::new(
            "127.0.0.1",
            server.port(),
            server.user(),
            password(server),
            PtySize::new(100, 30),
            known,
        )
        .with_connect_timeout(timeout),
    )
}

#[test]
fn comparing_a_fingerprint_takes_as_long_as_the_user_needs() {
    if skip("a slow trust decision") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    // The deadline is long enough that dialling and the key exchange fit inside it
    // comfortably, and the user's wait below is longer: that is the only way the
    // difference between the machine's clock and the user's can be observed.
    let deadline = Duration::from_secs(5);
    let mut session = impatient(server, KnownHostKey::Unknown, deadline);
    let RemoteEvent::HostKeyPrompt(prompt) = wait_for_outcome(&mut session) else {
        panic!("the first contact must ask about the identity");
    };
    assert_eq!(prompt.port, server.port());

    std::thread::sleep(deadline + Duration::from_secs(1));

    // Nothing may have been decided behind the user's back: no timeout, no session.
    let meanwhile = session.drain();
    for event in &meanwhile {
        assert!(
            !matches!(event, RemoteEvent::Failed(_) | RemoteEvent::Connected),
            "the server answered at once, so nothing may be reported while the question              is still open: {event:?}"
        );
    }
    assert!(
        session.answer_host_key(true),
        "the question is still open long after the machine deadline"
    );
    let outcome = wait_for_outcome(&mut session);
    assert!(
        matches!(outcome, RemoteEvent::Connected),
        "accepting after the deadline connects instead of timing out, got {outcome:?}"
    );
    session.close();
}

#[test]
fn a_question_nobody_answers_ends_undecided_without_a_session() {
    if skip("an abandoned trust decision") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let mut session = impatient(server, KnownHostKey::Unknown, Duration::from_secs(5));
    let RemoteEvent::HostKeyPrompt(prompt) = wait_for_outcome(&mut session) else {
        panic!("the first contact must ask about the identity");
    };

    // The form is closed while the question is on screen.
    session.close();

    let outcome = wait_for_outcome(&mut session);
    match outcome {
        RemoteEvent::Failed(ConnectError::HostKeyUndecided { presented }) => {
            assert_eq!(
                presented.fingerprint,
                prompt.fingerprint(),
                "the outcome names the identity that was never decided on"
            );
        }
        other => {
            panic!("an abandoned question is its own outcome, not a network failure, got {other:?}")
        }
    }

    // Nothing was stored, and no terminal was opened, because no decision was made.
    let store = scratch_trust("undecided");
    assert!(
        store.load().expect("first run").is_empty() && !store.path().exists(),
        "an undecided identity writes no trust record"
    );
}

#[test]
fn accepting_the_identity_connects_stores_it_and_reconnects_without_a_question() {
    if skip("accepting a host identity") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let expected = server.host_key_fingerprint();
    let store = scratch_trust("accepted");
    let mut trust = store.load().expect("a first run is an empty library");

    // First contact: the identity is unknown, the user accepts it, and only then is
    // the record written.
    let presented = HostKey::new(
        "ssh-ed25519",
        expected.clone(),
        "AAAAC3NzaC1lZDI1NTE5AAAAIK6Lk1FqcnKXBppTRsW38vMVUrRnrLv6rQbxs6aDboAs",
    )
    .expect("a comparable identity");
    assert_eq!(
        trust.verdict("127.0.0.1", server.port(), &presented),
        TrustVerdict::Unknown
    );

    let mut session = connect(server, password(server), KnownHostKey::Unknown);
    let RemoteEvent::HostKeyPrompt(_prompt) = wait_for_outcome(&mut session) else {
        panic!("the first contact must ask about the identity");
    };
    assert!(session.answer_host_key(true), "the acceptance is delivered");
    let outcome = wait_for_outcome(&mut session);
    assert!(
        matches!(outcome, RemoteEvent::Connected),
        "an accepted identity must connect, got {outcome:?}"
    );

    trust
        .accept("127.0.0.1", server.port(), &presented, 1_700_000_000)
        .expect("the accepted identity is stored");
    store.save(&trust).expect("the trust file is written");
    assert_eq!(
        store
            .load()
            .expect("reload")
            .verdict("127.0.0.1", server.port(), &presented),
        TrustVerdict::Trusted,
        "the record survives a reload, so the next start trusts the host"
    );

    // A real remote shell: input, Chinese output, and a size the server really sees.
    session
        .write("echo shellune-你好-ssh\n".as_bytes())
        .expect("input reaches the remote shell");
    let output = wait_for_output(&mut session, "shellune-你好-ssh");

    session
        .resize(PtySize::new(120, 40))
        .expect("the resize reaches the connection");
    session
        .write(b"stty size\n")
        .expect("input reaches the remote shell");
    // stty reads the size the pseudo terminal really has, so this line only appears
    // if the window-change request reached the server's terminal.
    let after_resize = wait_for_output(&mut session, "40 120");
    assert!(
        after_resize.contains("40 120"),
        "the remote terminal reports the size the window asked for: {after_resize:?}"
    );
    session
        .write(b"echo after-resize-ok\n")
        .expect("input still reaches the shell after the resize");
    wait_for_output(&mut session, "after-resize-ok");
    assert!(
        !output.is_empty(),
        "the shell answered before the resize as well"
    );

    session.write(b"exit\n").expect("the shell can be ended");
    let deadline = Instant::now() + PATIENCE;
    loop {
        if session
            .drain()
            .iter()
            .any(|event| matches!(event, RemoteEvent::Exited { .. }))
        {
            break;
        }
        assert!(Instant::now() < deadline, "the remote shell never exited");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Second contact: the identity is known, so no question may be asked.
    let mut again = connect(server, password(server), trusted(&expected));
    let outcome = wait_for_outcome(&mut again);
    assert!(
        matches!(outcome, RemoteEvent::Connected),
        "a trusted identity connects without asking, got {outcome:?}"
    );
    again.close();
    session.close();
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
}

#[test]
fn every_supported_authentication_method_reaches_the_same_server() {
    if skip("authentication methods") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let fingerprint = server.host_key_fingerprint();

    // Password: the right one connects.
    let mut session = connect(server, password(server), trusted(&fingerprint));
    assert!(
        matches!(wait_for_outcome(&mut session), RemoteEvent::Connected),
        "the documented password must connect"
    );
    session.close();

    // Password: the wrong one fails, and the failure carries no secret.
    let mut wrong = connect(
        server,
        AuthMethod::password("not-the-password"),
        trusted(&fingerprint),
    );
    match wait_for_outcome(&mut wrong) {
        RemoteEvent::Failed(error) => {
            assert!(
                !error.to_string().contains("not-the-password"),
                "an error must never repeat the password: {error}"
            );
            assert!(
                error.is_retryable(),
                "a rejected password is retryable with another method"
            );
        }
        other => panic!("a wrong password must not connect, got {other:?}"),
    }

    // Retrying with another method, on the same host, right after the failure.
    let mut keyed = connect(
        server,
        AuthMethod::key_file(server.client_key().to_string_lossy().into_owned(), None),
        trusted(&fingerprint),
    );
    let outcome = wait_for_outcome(&mut keyed);
    assert!(
        matches!(outcome, RemoteEvent::Connected),
        "the key the server authorizes must connect, got {outcome:?}"
    );
    keyed.close();

    // The same key again, this time protected by a passphrase.
    let mut encrypted = connect(
        server,
        AuthMethod::key_file(
            server.client_key_encrypted().to_string_lossy().into_owned(),
            Some(SecretString::new(KEY_PASSPHRASE)),
        ),
        trusted(&fingerprint),
    );
    assert!(
        matches!(wait_for_outcome(&mut encrypted), RemoteEvent::Connected),
        "a passphrase protected key must decrypt and connect"
    );
    encrypted.close();

    // A wrong passphrase is a decryption problem, not a server rejection.
    let mut wrong_passphrase = connect(
        server,
        AuthMethod::key_file(
            server.client_key_encrypted().to_string_lossy().into_owned(),
            Some(SecretString::new("not-the-passphrase")),
        ),
        trusted(&fingerprint),
    );
    match wait_for_outcome(&mut wrong_passphrase) {
        RemoteEvent::Failed(error) => {
            assert!(
                matches!(error, ConnectError::KeyDecryptFailed { .. })
                    || matches!(error, ConnectError::KeyEncrypted { .. }),
                "a wrong passphrase must be named as a key problem, got {error}"
            );
            assert!(
                !error.to_string().contains("not-the-passphrase"),
                "an error must never repeat the passphrase: {error}"
            );
        }
        other => panic!("a wrong passphrase must not connect, got {other:?}"),
    }

    // The system agent: whatever this machine really has, the answer must be a real
    // one, and an unavailable agent must be named.
    let kind = shellune_ssh::agent::default_kind();
    let mut agent = connect(server, AuthMethod::agent(kind), trusted(&fingerprint));
    match wait_for_outcome(&mut agent) {
        RemoteEvent::Connected => {
            eprintln!(
                "measured: the {} authenticated this connection",
                kind.label()
            );
        }
        RemoteEvent::Failed(error) => {
            assert!(
                matches!(
                    error,
                    ConnectError::AgentUnavailable { .. } | ConnectError::AgentHasNoIdentity { .. }
                ),
                "an agent that cannot be used must say so, got {error}"
            );
            eprintln!("measured: {} is unavailable: {error}", kind.label());
        }
        other => panic!("the agent attempt must end in a real answer, got {other:?}"),
    }
}

/// A managed key's whole journey against a real sshd: a file key is imported into
/// memory and authenticates after its file is moved away, an encrypted copy opens
/// only with its passphrase, and a key the application generated itself is
/// authorized from its public material and signs in from memory alone.
#[test]
fn a_managed_key_signs_in_from_memory_after_its_file_is_moved_away() {
    if skip("managed keys against a real server") {
        return;
    }
    // A server of its own, because this test moves that server's key file.
    static OWN: OnceLock<Result<Mutex<Harness>, fixture::Unavailable>> = OnceLock::new();
    let server = OWN.get_or_init(|| fixture::server("managed").map(Mutex::new));
    let server = match server {
        Ok(server) => server,
        Err(reason) => panic!("the managed-key server could not be started: {reason}"),
    };
    let server = server.lock().unwrap_or_else(|error| error.into_inner());
    let fingerprint = server.host_key_fingerprint();

    // The password still works on this server, so what follows is about the keys.
    let mut password = connect(&server, password(&server), trusted(&fingerprint));
    assert!(
        matches!(wait_for_outcome(&mut password), RemoteEvent::Connected),
        "the documented password must connect"
    );
    password.close();

    // Import the server's own client key from the file's text: parse it, check it
    // against ssh-keygen's own fingerprint, and keep only the PEM in memory.
    let pem_text = std::fs::read_to_string(server.client_key()).expect("the client key is read");
    let imported = keys::import_private_key(&SecretString::new(pem_text.clone()), None)
        .expect("the client key imports");
    let public = keys::public_data(&imported).expect("public material");
    let printed = server_printed_fingerprint(&server, server.client_key());
    assert_eq!(
        public.fingerprint, printed,
        "the import must carry the fingerprint ssh-keygen printed for this key"
    );

    // The original file is moved away, so nothing that follows can read it.
    let moved = server.client_key().with_extension("moved-away");
    server
        .as_root(&format!(
            "mv '{}' '{}'",
            server.client_key().display(),
            moved.display()
        ))
        .expect("the key file is moved");
    assert!(
        !server.client_key().exists(),
        "the original key file is really gone"
    );
    let mut without_file = connect(
        &server,
        AuthMethod::key_file(server.client_key().to_string_lossy().into_owned(), None),
        trusted(&fingerprint),
    );
    match wait_for_outcome(&mut without_file) {
        RemoteEvent::Failed(error) => assert!(
            matches!(error, ConnectError::KeyUnreadable { .. }),
            "a moved key file must be reported unreadable, got {error}"
        ),
        other => panic!("a key file that is gone must not connect, got {other:?}"),
    }
    without_file.close();

    // The managed key still signs in: it lives in memory, not in the file.
    let mut managed = connect(
        &server,
        AuthMethod::managed_key(SecretString::new(pem_text)),
        trusted(&fingerprint),
    );
    assert!(
        matches!(wait_for_outcome(&mut managed), RemoteEvent::Connected),
        "the key in memory must connect after its file was moved away"
    );
    managed
        .write(b"echo managed-after-move\n")
        .expect("input reaches the remote shell");
    let output = wait_for_output(&mut managed, "managed-after-move");
    assert!(!output.is_empty());
    managed.close();

    // The passphrase-protected copy of the same key: a wrong passphrase is
    // refused before any connection, the right one unlocks the one-time PEM.
    let encrypted_text =
        std::fs::read_to_string(server.client_key_encrypted()).expect("the encrypted copy is read");
    let wrong = keys::import_private_key(
        &SecretString::new(encrypted_text.clone()),
        Some(&SecretString::new("not-the-passphrase")),
    )
    .expect_err("the wrong passphrase cannot decrypt");
    assert_eq!(wrong, ManagedKeyError::PassphraseRejected);
    assert!(
        !wrong.to_string().contains("not-the-passphrase"),
        "an error must never repeat the passphrase: {wrong}"
    );
    let unlocked = keys::import_private_key(
        &SecretString::new(encrypted_text),
        Some(&SecretString::new(KEY_PASSPHRASE)),
    )
    .expect("the right passphrase unlocks the copy");
    let one_time = keys::export_private_key(&unlocked, None).expect("a one-time PEM");
    let mut from_encrypted = connect(
        &server,
        AuthMethod::managed_key(one_time),
        trusted(&fingerprint),
    );
    assert!(
        matches!(
            wait_for_outcome(&mut from_encrypted),
            RemoteEvent::Connected
        ),
        "the unlocked copy must connect from memory"
    );
    from_encrypted.close();

    // A key the application generated: the server learns it from the public
    // material alone, and the private half never becomes a file.
    let generated = keys::generate(ManagedKeyKind::Ed25519).expect("an Ed25519 generates");
    let generated_public = keys::public_data(&generated).expect("public material");
    server
        .as_user(&format!(
            "printf '%s\\n' '{}' >> \"$HOME/.ssh/authorized_keys\"",
            generated_public.authorized_key
        ))
        .expect("the generated key is authorized");
    let generated_pem = keys::export_private_key(&generated, None).expect("a plain export");
    let mut from_generated = connect(
        &server,
        AuthMethod::managed_key(generated_pem),
        trusted(&fingerprint),
    );
    match wait_for_outcome(&mut from_generated) {
        RemoteEvent::Connected => {
            from_generated
                .write(b"echo generated-in-memory\n")
                .expect("input reaches the remote shell");
            wait_for_output(&mut from_generated, "generated-in-memory");
        }
        other => panic!("the generated key must connect, got {other:?}"),
    }
    from_generated.close();
}

/// The fingerprint ssh-keygen itself prints for a key file the server owns.
fn server_printed_fingerprint(server: &Harness, key: std::path::PathBuf) -> String {
    let output = server
        .as_root(&format!("ssh-keygen -lf '{}'", key.display()))
        .expect("ssh-keygen reads the key");
    output
        .split_whitespace()
        .find(|field| field.starts_with("SHA256:"))
        .expect("ssh-keygen printed a fingerprint")
        .to_owned()
}

#[test]
fn an_address_that_refuses_the_connection_shows_no_session() {
    if skip("refused connection") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let fingerprint = server.host_key_fingerprint();
    // Port 1 on the loopback interface is not a server; the attempt must say so and
    // must never report a live session.
    let mut session = RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        1,
        server.user(),
        password(server),
        PtySize::new(80, 24),
        trusted(&fingerprint),
    ));
    match wait_for_outcome(&mut session) {
        RemoteEvent::Failed(error) => {
            assert!(
                error.is_transport_failure(),
                "a refused connection is a transport failure: {error}"
            );
        }
        other => panic!("an unreachable port must not connect, got {other:?}"),
    }
}

#[test]
fn remote_shell_integration_markers_are_command_blocks_and_not_the_process_exit() {
    if skip("remote command blocks") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let fingerprint = server.host_key_fingerprint();
    let mut session = connect(server, password(server), trusted(&fingerprint));
    assert!(
        matches!(wait_for_outcome(&mut session), RemoteEvent::Connected),
        "the remote shell must be running before it can report markers"
    );

    let mut core = TerminalCore::new(100, 30, 2000);
    core.set_presentation(TerminalMode::Integrated);
    // The banner is ordinary output. It is not a command block.
    let _ = pump_remote(&mut session, &mut core);

    session
        .write(
            b"printf '\\033]133;A\\a\\033]133;B\\aecho hello\\033]133;C\\a\\r\\nhello-block\\r\\n'\n",
        )
        .expect("the marker command is sent");
    wait_remote(
        &mut session,
        &mut core,
        "the running remote block",
        |core| {
            core.command_blocks().iter().any(|block| {
                block.command.contains("echo hello")
                    && block.output.contains("hello-block")
                    && !block.status.is_success()
            })
        },
    );
    std::thread::sleep(Duration::from_millis(30));
    session
        .write(b"printf '\\033]133;D;0\\a'\n")
        .expect("the end marker is sent");
    wait_remote(
        &mut session,
        &mut core,
        "the finished remote block",
        |core| {
            core.command_blocks().iter().any(|block| {
                block.command.contains("echo hello")
                    && block.status.is_success()
                    && block.duration.is_some()
            })
        },
    );
    let finished = core
        .command_blocks()
        .into_iter()
        .find(|block| block.command.contains("echo hello"))
        .expect("the remote block");
    assert_eq!(finished.status, BlockStatus::Exited(0));
    assert!(finished.output.contains("hello-block"));
    let duration = finished.duration.expect("the markers measured a duration");
    assert!(duration.as_millis() >= 1, "{duration:?}");

    session
        .write(
            b"printf '\\033]133;A\\a\\033]133;B\\afalse-cmd\\033]133;C\\a\\r\\nnope\\r\\n\\033]133;D\\a'\n",
        )
        .expect("the unknown-exit command is sent");
    wait_remote(
        &mut session,
        &mut core,
        "the unknown remote block",
        |core| {
            core.command_blocks()
                .iter()
                .any(|block| block.command.contains("false-cmd") && !block.status.is_success())
        },
    );

    session
        .write(b"printf '\\033[?1049h'\n")
        .expect("the alternate screen is requested");
    wait_remote(
        &mut session,
        &mut core,
        "the remote alternate screen",
        |core| core.mode().contains(TermMode::ALT_SCREEN) && core.shows_classic_grid(),
    );
    session
        .write(b"printf '\\033[?1049l'\n")
        .expect("the primary screen is requested");
    wait_remote(
        &mut session,
        &mut core,
        "the remote primary screen",
        |core| {
            !core.mode().contains(TermMode::ALT_SCREEN)
                && core
                    .search_history("hello-block", SearchOptions::literal())
                    .is_ok_and(|hits| !hits.is_empty())
        },
    );

    session
        .write(b"exit 7\n")
        .expect("the remote shell can exit");
    let deadline = Instant::now() + PATIENCE;
    let mut process_code = None;
    while process_code.is_none() {
        for event in session.drain() {
            match event {
                RemoteEvent::Data(bytes) => {
                    core.feed(&bytes);
                }
                RemoteEvent::Exited { code } => process_code = Some(code),
                RemoteEvent::Failed(error) => panic!("the remote shell failed: {error}"),
                _ => {}
            }
        }
        if Instant::now() > deadline {
            panic!("the remote shell never exited");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // The server may report the shell status or only that the channel closed.
    // Either way that status is not a command-block exit code.
    assert!(process_code.is_some(), "the remote shell exited");
    let after = core.command_blocks();
    let hello = after
        .iter()
        .find(|block| block.command.contains("echo hello"))
        .expect("the finished block is still the one the markers reported");
    let failed = after
        .iter()
        .find(|block| block.command.contains("false-cmd"))
        .expect("the unknown block is still the one the markers reported");
    assert_eq!(hello.status, BlockStatus::Exited(0));
    assert_eq!(failed.status, BlockStatus::Unknown);
    assert!(!failed.status.is_success());
    assert!(
        after
            .iter()
            .all(|block| block.status != BlockStatus::Exited(7)),
        "the process exit is not applied to a command block: {after:?}"
    );
}

#[test]
fn history_completion_and_remote_path_tab_in_an_ssh_shell() {
    // A supplied disposable loopback sshd also exercises this case on hosts
    // without the default WSL distribution. Its host key is pinned out of band.
    let mut session = if let Ok(port) = std::env::var("SHELLUNE_COMPLETION_FIXTURE_PORT") {
        let setting = |name| {
            std::env::var(format!("SHELLUNE_COMPLETION_FIXTURE_{name}"))
                .expect("missing SSH fixture setting")
        };
        RemoteSession::connect(ConnectRequest::new(
            "127.0.0.1",
            port.parse().expect("invalid SSH fixture port"),
            setting("USER"),
            AuthMethod::password(setting("PASSWORD")),
            PtySize::new(100, 30),
            trusted(&setting("FP")),
        ))
    } else {
        if skip("remote completion") {
            return;
        }
        let server = shared().as_ref().expect("a server");
        connect(
            server,
            password(server),
            trusted(&server.host_key_fingerprint()),
        )
    };
    assert!(matches!(
        wait_for_outcome(&mut session),
        RemoteEvent::Connected
    ));
    let mut core = TerminalCore::new(100, 30, 2000);
    // Run a real interactive line editor, with a file which exists only inside
    // the disposable SSH server. Prompt hooks are scoped to the child shell.
    session.write(b"exec bash --noprofile --norc -i\n").unwrap();
    session.write(br#"cd "$(mktemp -d)" && touch shellune-remote-only; PS1='\[\e]133;A\a\]remote> \[\e]133;B\a\]'; PS0=$'\e]133;C\a'; PROMPT_COMMAND="printf '\033]133;D;0\a'"
"#).unwrap();
    session.write(b"echo remote-completion\n").unwrap();
    wait_remote(
        &mut session,
        &mut core,
        "the remote command entered history",
        |core| {
            core.command_blocks()
                .iter()
                .any(|block| block.command == "echo remote-completion" && block.status.is_success())
        },
    );
    session.write(b"echo rem").unwrap();
    wait_remote(
        &mut session,
        &mut core,
        "the remote history candidate",
        |core| core.history_completion() == Some("ote-completion"),
    );
    session
        .write(core.history_completion().unwrap().as_bytes())
        .unwrap();
    session.write(b"-edited\n").unwrap();
    wait_remote(
        &mut session,
        &mut core,
        "the edited command executed remotely",
        |core| {
            core.command_blocks().iter().any(|block| {
                block.command == "echo remote-completion-edited"
                    && block.output.contains("remote-completion-edited")
            })
        },
    );
    session.write(b"cat shellune-remo").unwrap();
    wait_remote(
        &mut session,
        &mut core,
        "the remote-only path prefix",
        |core| {
            core.snapshot()
                .text()
                .iter()
                .any(|line| line.contains("remote> cat shellune-remo"))
        },
    );
    assert_eq!(core.history_completion(), None);
    session.write(b"\t").unwrap();
    wait_remote(
        &mut session,
        &mut core,
        "remote Bash completes its own filename",
        |core| {
            core.snapshot()
                .text()
                .iter()
                .any(|line| line.contains("remote> cat shellune-remote-only"))
        },
    );
    session.write(b"\x15exit\n").unwrap();
}

fn pump_remote(session: &mut RemoteSession, core: &mut TerminalCore) -> bool {
    let mut exited = false;
    for event in session.drain() {
        match event {
            RemoteEvent::Data(bytes) => {
                core.feed(&bytes);
            }
            RemoteEvent::Exited { .. } => exited = true,
            RemoteEvent::Failed(error) => panic!("the remote shell failed: {error}"),
            _ => {}
        }
    }
    exited
}

fn wait_remote(
    session: &mut RemoteSession,
    core: &mut TerminalCore,
    what: &str,
    mut ready: impl FnMut(&TerminalCore) -> bool,
) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        pump_remote(session, core);
        if ready(core) {
            return;
        }
        if Instant::now() > deadline {
            let screen = core.snapshot().text().join("\n");
            panic!("timed out waiting for {what}; the screen held:\n{screen}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
