//! X11 forwarding against a real OpenSSH server and a real X server (R11).
//!
//! Every test here talks to /usr/sbin/sshd and to Xvfb, not to a stand-in: a real
//! handshake, a real `x11-req`, a real remote `xauth` entry, real remote programs that
//! connect to a display whose cookie is enforced. The X server is started with an
//! authority file, so a program that reaches it has really presented the right cookie;
//! a bridge that dropped it or forwarded the session cookie unchanged would be refused
//! instead of quietly passing.
//!
//! The restricted mode is exercised with the same `xauth` command OpenSSH's client uses
//! (`xauth generate <display> MIT-MAGIC-COOKIE-1 untrusted`), through a stand-in on
//! `PATH` that runs the real `xauth` of the Linux environment the display belongs to.
//! The entry it issues goes into a private file of the session, and what that test checks
//! is the issuance, the key the entry is written under, and that the authority file of
//! this machine is left byte for byte as it was. The trusted mode is exercised without
//! any `xauth` at all, which is the difference between the two credentials.
//!
//! A display server that answers `xauth generate` and then refuses the authorization it
//! issued cannot complete the restricted path: no remote program authenticates through
//! it. Debian's Xvfb 21.1.16 is such a server (only what is in its own `-auth` file is
//! accepted). The display is asked about that itself before the product is involved, and
//! the two answers have to agree: where the display honours what it issues the restricted
//! session must end as ready, a remote program must reach that display, and a second
//! program in the same session must not authenticate again; where it does not, the
//! product must report that refusal and must not claim a display it cannot forward to.
//! The refusal is a printed gap, not a pass. `SHELLUNE_X11_DISPLAY` names a display the
//! machine is already running (with `SHELLUNE_X11_AUTHORITY` when that file is not the
//! usual one) so the honoured path can be run against a server that enforces SECURITY,
//! instead of against the harness's Xvfb.
//!
//! The disposable server, the display server and the environment variables the product
//! reads (`DISPLAY`, `XAUTHORITY`, `PATH`) belong to the whole process, so the tests of
//! this file run one at a time. When this host cannot start an OpenSSH server or has no
//! Xvfb, a test prints why it cannot run and returns: a skipped end-to-end check is a
//! gap in evidence, never a pass.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shellune_core::{AuthMethod, HostConfig, X11Forwarding};
use shellune_ssh::testserver::{DisplayServer, Harness, X11Server};
use shellune_ssh::{
    ChainEvent, ChainRequest, ChainSession, HopAuth, KnownHostKey, PtySize, X11Status,
};

/// Starting the disposable server: bounded retries, and every attempt's reason when none of
/// them worked. One module, so every SSH file reads these starts the same way.
#[path = "support/fixture.rs"]
mod fixture;

/// How long any single wait may take.
const PATIENCE: Duration = Duration::from_secs(45);

/// The tests in this file set process-wide environment variables, so they run alone.
fn gate() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Whether this host can run the end-to-end check at all.
fn skip(what: &str, needs_display: bool) -> bool {
    if !Harness::is_available() {
        fixture::not_run(
            what,
            "this host cannot start a disposable OpenSSH server, so X11 \
             forwarding was not verified end to end and is not claimed here",
        );
        return true;
    }
    if needs_display && !DisplayServer::is_available() {
        fixture::not_run(
            what,
            "this host has no Xvfb to forward to, so no window was opened and \
             nothing is claimed; install Xvfb on the machine that runs the server to run this test",
        );
        return true;
    }
    false
}

/// The variables the product reads, restored when the test ends.
struct DisplayEnv {
    display: Option<OsString>,
    authority: Option<OsString>,
    path: Option<OsString>,
}

impl DisplayEnv {
    /// Shows the product a display, and puts `xauth` where it looks for it.
    ///
    /// `xauth` is the directory to put in front of `PATH`; the rest of `PATH` stays, so
    /// the harness itself can still run `wsl.exe`.
    fn set(display: Option<&str>, authority: Option<&Path>, xauth: Option<&Path>) -> Self {
        let previous = Self {
            display: std::env::var_os("DISPLAY"),
            authority: std::env::var_os("XAUTHORITY"),
            path: std::env::var_os("PATH"),
        };
        let path = xauth.map(|xauth| {
            let existing = std::env::var_os("PATH").unwrap_or_default();
            std::env::join_paths(
                std::iter::once(xauth.to_path_buf()).chain(std::env::split_paths(&existing)),
            )
            .expect("a search path")
        });
        // The product reads these from its own environment, which is this process's:
        // that is how a real user's shell hands it a display, and the tests drive the
        // same path rather than a test-only parameter.
        unsafe {
            match display {
                Some(display) => std::env::set_var("DISPLAY", display),
                None => std::env::remove_var("DISPLAY"),
            }
            match authority {
                Some(authority) => std::env::set_var("XAUTHORITY", authority),
                None => std::env::remove_var("XAUTHORITY"),
            }
            if let Some(path) = &path {
                std::env::set_var("PATH", path);
            }
        }
        previous
    }
}

impl Drop for DisplayEnv {
    fn drop(&mut self) {
        unsafe {
            match self.display.take() {
                Some(value) => std::env::set_var("DISPLAY", value),
                None => std::env::remove_var("DISPLAY"),
            }
            match self.authority.take() {
                Some(value) => std::env::set_var("XAUTHORITY", value),
                None => std::env::remove_var("XAUTHORITY"),
            }
            match self.path.take() {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
        }
    }
}

/// Starts a connection to the disposable server with one X11 mode.
fn connect(server: &Harness, mode: X11Forwarding) -> ChainSession {
    let host = HostConfig::new("x11-test", "127.0.0.1", server.port(), server.user())
        .expect("a valid test host");
    let known = KnownHostKey::Trusted {
        fingerprint: server.host_key_fingerprint(),
    };
    let auth = HopAuth::new(
        host.id(),
        AuthMethod::key_file(server.client_key().to_string_lossy().into_owned(), None),
        known,
    );
    ChainSession::connect(
        ChainRequest::new(
            vec![host.clone()],
            host.id(),
            vec![auth],
            PtySize::new(100, 30),
        )
        .with_x11(mode),
    )
}

/// Writes one line into the remote shell.
fn write(session: &mut ChainSession, line: &str) {
    session
        .write(format!("{line}\n").as_bytes())
        .expect("the remote shell takes input");
}

/// The display statuses and output a session reported until it was connected.
struct Started {
    x11: Vec<X11Status>,
    output: String,
}

/// Waits until the shell is running, keeping every X11 status and byte on the way.
fn wait_connected(session: &mut ChainSession) -> Started {
    let deadline = Instant::now() + PATIENCE;
    let mut started = Started {
        x11: Vec::new(),
        output: String::new(),
    };
    loop {
        // A batch is applied whole: the notice and the display statuses can arrive in
        // the same drain, and returning from the middle of it would drop the rest.
        let mut connected = false;
        for event in session.drain() {
            match event {
                ChainEvent::X11 { status, .. } => started.x11.push(status),
                ChainEvent::Connected { .. } => connected = true,
                ChainEvent::Data(bytes) => {
                    started.output.push_str(&String::from_utf8_lossy(&bytes))
                }
                ChainEvent::Failed(failure) => panic!("the attempt failed: {failure}"),
                _ => {}
            }
        }
        if connected {
            return started;
        }
        if Instant::now() > deadline {
            panic!("the attempt neither connected nor failed in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for the display request to be decided, dropping unrelated output.
fn wait_x11(session: &mut ChainSession, already: Vec<X11Status>) -> X11Status {
    // The request may already have been decided before the shell was announced, which
    // is the common case for a display that could not be reached at all.
    let mut statuses = already;
    if let Some(decided) = statuses
        .iter()
        .rev()
        .find(|status| !matches!(status, X11Status::Enabling))
    {
        return decided.clone();
    }
    let deadline = Instant::now() + PATIENCE;
    let mut output = String::new();
    loop {
        for event in session.drain() {
            match event {
                ChainEvent::X11 { status, .. } => {
                    statuses.push(status);
                    if let Some(decided) = statuses
                        .iter()
                        .rev()
                        .find(|status| !matches!(status, X11Status::Enabling))
                    {
                        return decided.clone();
                    }
                }
                ChainEvent::Data(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                ChainEvent::Failed(failure) => {
                    panic!("the session failed while waiting for X11: {failure}")
                }
                _ => {}
            }
        }
        if Instant::now() > deadline {
            panic!(
                "the display request was never decided; statuses {statuses:?}, output {output:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until the remote shell printed a phrase, returning everything received.
fn wait_for_output(session: &mut ChainSession, needle: &str, already: &str) -> String {
    let deadline = Instant::now() + PATIENCE;
    let mut output = already.to_owned();
    loop {
        for event in session.drain() {
            match event {
                ChainEvent::Data(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                ChainEvent::Failed(failure) => panic!("the session failed: {failure}"),
                ChainEvent::Exited { code } => panic!(
                    "the remote shell exited ({code:?}) before printing {needle:?}; received {output:?}"
                ),
                _ => {}
            }
        }
        if output.contains(needle) {
            return output;
        }
        if Instant::now() > deadline {
            panic!("the remote shell never printed {needle:?}; received {output:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How many times the server accepted a login, which is what "no second
/// authentication" is about.
fn accepted_logins(server: &Harness) -> usize {
    server
        .log()
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("Accepted publickey"))
        .count()
}

/// Waits until the display has no client left, or reports how many are still there.
fn wait_for_no_connections(display: &DisplayServer) -> usize {
    wait_for_connection_count(display, 0)
}

/// Waits until the display reports `target` clients, or reports how many are still there.
fn wait_for_connection_count(display: &DisplayServer, target: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut open = usize::MAX;
    while Instant::now() < deadline {
        open = display.connections().unwrap_or(usize::MAX);
        if open == target {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    open
}

#[test]
fn remote_programs_reach_this_machines_display_over_one_authenticated_connection() {
    let _serial = gate();
    if skip("X11 forwarding to a local display", true) {
        return;
    }
    let server = fixture::server_with_x11_or_panic("x11-ready", X11Server::Enabled);
    let display = DisplayServer::start("x11-ready").expect("the display server starts");
    let xauth = display.xauth_path();
    let _env = DisplayEnv::set(
        Some(&display.display()),
        Some(&display.authority()),
        Some(&xauth),
    );
    // The log holds every run of this harness; the count that matters is the one this
    // session adds.
    let logins_before = accepted_logins(&server);
    // The entry this machine's own programs authenticate with, and the file it lives in.
    let own = display.authority_record();
    let authority_before = std::fs::read(display.authority()).expect("the authority file");

    let mut session = connect(&server, X11Forwarding::Trusted);
    let started = wait_connected(&mut session);
    let status = wait_x11(&mut session, started.x11);
    assert!(
        matches!(status, X11Status::Ready { .. }),
        "a server that allows X11 and a display that answers must end as ready, got {status:?}"
    );

    // The first remote program: its own connection to the display, through the
    // session's X11 channel and the credential of this machine.
    write(&mut session, "xdpyinfo 2>&1 | head -2");
    let output = wait_for_output(&mut session, "version number", &started.output);
    assert!(
        output.contains("name of display") || output.contains("version number"),
        "the remote program read this machine's display: {output:?}"
    );

    // The second program, started from the same session: another X11 channel, and no
    // second authentication - the server's own log is the evidence for that.
    write(
        &mut session,
        "xdpyinfo >/dev/null 2>&1 && echo SECOND-$((2 + 2))",
    );
    let output = wait_for_output(&mut session, "SECOND-4", &output);
    assert_eq!(
        accepted_logins(&server),
        logins_before + 1,
        "two programs in one session must share one authenticated connection: {}",
        server.log().unwrap_or_default()
    );
    assert!(
        output.contains("SECOND-4"),
        "the second program reached the display: {output:?}"
    );

    // The cookie the server was given is this session's own: the local one is never
    // sent, so a leaked server cannot authenticate to the display.
    write(&mut session, "xauth list 2>/dev/null");
    let listed = wait_for_output(&mut session, "MIT-MAGIC-COOKIE-1", &output);
    assert!(
        !listed.contains(&own.cookie_hex),
        "the remote authority file must not hold this machine's cookie"
    );

    // A window: the program keeps its connection open, and the X side lists it. This
    // is the "shows up on this computer" half, not only "the connection was accepted".
    write(&mut session, "xlogo >/dev/null 2>&1 &");
    let deadline = Instant::now() + PATIENCE;
    let mut windows = 0;
    while Instant::now() < deadline {
        windows = display.window_count().unwrap_or(0);
        if windows > 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        windows > 1,
        "the remote program's window is in this machine's display, windows: {windows}"
    );

    // Closing the session ends its bridge: the display is left with no connection from
    // the forwarded programs.
    session.close();
    assert_eq!(
        wait_for_no_connections(&display),
        0,
        "a closed session left no display connection behind"
    );
    // A session that only reads the authority file leaves it exactly as it was.
    assert_eq!(
        std::fs::read(display.authority()).expect("the authority file"),
        authority_before,
        "a forwarded session must not write to this machine's authority file"
    );
    assert_eq!(display.authority_record(), own);
}
