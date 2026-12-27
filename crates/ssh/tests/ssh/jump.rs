//! Jump chains and ProxyCommand against a real process, and against OpenSSH when
//! this host can start one (R10, R12).
//!
//! The graph checks and the "do not run the command" checks always run. The
//! two-hop shell, per-node trust, auth failure, identity change and disconnect
//! checks need the disposable OpenSSH server. When that server cannot be
//! started the test says so and returns; it does not pretend the hop was proved.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use shellune_core::{AuthMethod, HostConfig, HostId};
use shellune_ssh::{
    ChainEvent, ChainFailure, ChainRequest, ChainSession, HopAuth, HopLocation, KnownHostKey,
    PtySize,
};

const PATIENCE: Duration = Duration::from_secs(45);

fn scratch(name: &str) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "shellune-jump-{}-{}-{name}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&path);
    path
}

fn tool() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ssh-jump-tool");
        std::fs::create_dir_all(&dir).expect("the tool directory can be created");
        let source = dir.join("tool.rs");
        let executable = dir.join(if cfg!(windows) { "tool.exe" } else { "tool" });
        std::fs::write(&source, TOOL).expect("the tool source can be written");
        let output = Command::new("rustc")
            .args(["--edition", "2021", "-O"])
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .output()
            .expect("rustc can be started");
        assert!(
            output.status.success(),
            "rustc failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        executable
    })
    .clone()
}

const TOOL: &str = r#"
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::thread;
use std::time::Duration;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("sleep") => {
            let pid_path = args.next().expect("pid file");
            let done_path = args.next().expect("done file");
            std::fs::write(&pid_path, std::process::id().to_string()).expect("pid");
            thread::sleep(Duration::from_secs(120));
            let _ = std::fs::write(&done_path, "done");
        }
        Some("bridge") => {
            let pid_path = args.next().expect("pid file");
            let host = args.next().expect("host");
            let port: u16 = args.next().expect("port").parse().expect("port");
            std::fs::write(&pid_path, std::process::id().to_string()).expect("pid");
            let mut socket = TcpStream::connect((host.as_str(), port)).expect("connect");
            let _ = socket.set_nodelay(true);
            let mut outbound = socket.try_clone().expect("clone");
            thread::spawn(move || {
                let mut stdout = io::stdout();
                let mut buf = [0u8; 8192];
                loop {
                    match outbound.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => {
                            if stdout.write_all(&buf[..count]).is_err() {
                                break;
                            }
                            let _ = stdout.flush();
                        }
                    }
                }
            });
            let mut stdin = io::stdin();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if socket.write_all(&buf[..count]).is_err() {
                            break;
                        }
                        let _ = socket.flush();
                    }
                }
            }
        }
        _ => std::process::exit(2),
    }
}
"#;

fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

fn sleep_command(pid_file: &Path, done_file: &Path) -> String {
    format!(
        "{} sleep {} {}",
        quoted(&tool()),
        quoted(pid_file),
        quoted(done_file)
    )
}

fn host(name: &str, port: u16, user: &str) -> HostConfig {
    HostConfig::new(name, "127.0.0.1", port, user).expect("valid host")
}

fn chain(
    hosts: Vec<HostConfig>,
    target: HostId,
    auth: Vec<HopAuth>,
    timeout: Duration,
) -> ChainSession {
    ChainSession::connect(
        ChainRequest::new(hosts, target, auth, PtySize::new(80, 24)).with_connect_timeout(timeout),
    )
}

fn wait_match(session: &mut ChainSession, matches: impl FnMut(&ChainEvent) -> bool) -> ChainEvent {
    try_wait_match(session, matches).unwrap_or_else(|reason| panic!("{reason}"))
}

/// The same wait, reporting a chain that failed or stayed silent instead of panicking.
///
/// A hop that could not be dialled is a fact about the machine the test runs on, and a
/// caller that may try once more needs it as a reason. A failure is reported as soon as
/// the chain states it, so a retry costs seconds instead of the whole patience of the wait.
fn try_wait_match(
    session: &mut ChainSession,
    mut matches: impl FnMut(&ChainEvent) -> bool,
) -> Result<ChainEvent, String> {
    let deadline = Instant::now() + PATIENCE;
    let mut held = Vec::new();
    loop {
        match session.try_event() {
            Some(event) if matches(&event) => return Ok(event),
            Some(ChainEvent::Failed(failure)) => {
                return Err(format!("the chain failed while waiting: {failure}"));
            }
            Some(event) => held.push(event),
            None => {
                if Instant::now() > deadline {
                    return Err(format!(
                        "the chain did not report the expected event; held {held:?}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn wait_failed(session: &mut ChainSession) -> ChainFailure {
    match wait_match(session, |event| matches!(event, ChainEvent::Failed(_))) {
        ChainEvent::Failed(failure) => failure,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn wait_proxy(session: &mut ChainSession) -> (HopLocation, String) {
    try_wait_proxy(session).unwrap_or_else(|reason| panic!("{reason}"))
}

/// The same, as a reason, for a caller that may dial again.
fn try_wait_proxy(session: &mut ChainSession) -> Result<(HopLocation, String), String> {
    match try_wait_match(session, |event| {
        matches!(event, ChainEvent::ProxyConfirmation { .. })
    })? {
        ChainEvent::ProxyConfirmation { hop, command } => Ok((hop, command)),
        other => Err(format!(
            "expected a ProxyCommand confirmation, got {other:?}"
        )),
    }
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist");
        let text = String::from_utf8_lossy(&output.stdout);
        text.split(',')
            .any(|column| column.trim().trim_matches('"') == pid.to_string())
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
}

fn wait_dead(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("process {pid} was still running after the chain stopped it");
}

fn wait_pid_file(path: &Path) -> u32 {
    try_wait_pid_file(path).unwrap_or_else(|reason| panic!("{reason}"))
}

/// The same wait, reporting the unanswered file so a caller can try the dial again.
fn try_wait_pid_file(path: &Path) -> Result<u32, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return Ok(pid);
        }
        if Instant::now() > deadline {
            return Err(format!(
                "the ProxyCommand never wrote its pid to {}",
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_proxy_command_does_not_run_until_it_is_confirmed_and_a_refusal_starts_nothing() {
    let pid_file = scratch("ask-pid");
    let done_file = scratch("ask-done");
    let mut web = host("web", 1, "deploy");
    web.set_proxy_command(Some(sleep_command(&pid_file, &done_file)))
        .expect("no proxy is set");
    let mut session = chain(
        vec![web.clone()],
        web.id(),
        vec![HopAuth::new(
            web.id(),
            AuthMethod::password("hunter2"),
            KnownHostKey::Unknown,
        )],
        Duration::from_secs(5),
    );
    let (hop, command) = wait_proxy(&mut session);
    assert_eq!(hop.host_id, web.id());
    assert!(command.contains(&quoted(&tool())), "{command}");
    assert!(
        !command.contains("%h"),
        "tokens are expanded before confirmation: {command}"
    );
    assert!(!pid_file.exists(), "seeing the command must not start it");
    std::thread::sleep(Duration::from_millis(250));
    assert!(!pid_file.exists());
    assert!(
        !session.confirm_proxy(HostId::new(), true),
        "another hop cannot confirm this command"
    );
    assert!(!pid_file.exists());
    assert!(session.confirm_proxy(web.id(), false));
    let failure = wait_failed(&mut session);
    assert!(
        matches!(failure, ChainFailure::ProxyNotConfirmed { .. }),
        "{failure}"
    );
    assert!(failure.to_string().contains("was not run"), "{failure}");
    assert!(!failure.to_string().contains("hunter2"), "{failure}");
    assert!(!pid_file.exists());
    assert!(!done_file.exists());
}

#[test]
fn a_confirmed_command_is_stopped_when_the_attempt_is_cancelled_or_fails() {
    let pid_file = scratch("live-pid");
    let done_file = scratch("live-done");
    let mut web = host("web", 1, "deploy");
    web.set_proxy_command(Some(sleep_command(&pid_file, &done_file)))
        .expect("no proxy is set");
    let mut session = chain(
        vec![web.clone()],
        web.id(),
        vec![HopAuth::new(
            web.id(),
            AuthMethod::password("hunter2"),
            KnownHostKey::Unknown,
        )],
        Duration::from_secs(3),
    );
    let (hop, _) = wait_proxy(&mut session);
    assert!(session.confirm_proxy(hop.host_id, true));
    let pid = wait_pid_file(&pid_file);
    assert!(process_alive(pid), "the confirmed command is running");
    session.close();
    let failure = wait_failed(&mut session);
    assert!(
        matches!(failure, ChainFailure::Cancelled { .. }),
        "{failure}"
    );
    wait_dead(pid);
    assert!(
        !done_file.exists(),
        "cancellation must stop the command before it finishes"
    );

    let pid_file = scratch("fail-pid");
    let done_file = scratch("fail-done");
    let mut web = host("web", 1, "deploy");
    web.set_proxy_command(Some(sleep_command(&pid_file, &done_file)))
        .expect("no proxy is set");
    let mut session = chain(
        vec![web.clone()],
        web.id(),
        vec![HopAuth::new(
            web.id(),
            AuthMethod::password("hunter2"),
            KnownHostKey::Unknown,
        )],
        Duration::from_secs(2),
    );
    let (hop, _) = wait_proxy(&mut session);
    assert!(session.confirm_proxy(hop.host_id, true));
    let pid = wait_pid_file(&pid_file);
    let failure = wait_failed(&mut session);
    assert!(
        matches!(
            failure,
            ChainFailure::Hop { .. } | ChainFailure::Cancelled { .. }
        ),
        "{failure}"
    );
    assert!(!failure.to_string().contains("hunter2"), "{failure}");
    wait_dead(pid);
    assert!(
        !done_file.exists(),
        "a failed attempt must stop the command"
    );
}
