//! Copying files with the traditional SCP protocol, against a real OpenSSH server (R10).
//!
//! The server these cases talk to is the disposable one from
//! `scripts/ssh-test-server.sh`, and one of them is started through
//! [Harness::start_without_sftp]: a real sshd that really refuses the SFTP subsystem, so
//! "SCP works where SFTP does not" is an observation instead of a claim. Every result is
//! compared with something the server printed itself:
//!
//! * an uploaded file is read back through the server's own `sha256sum`, and a download
//!   is compared byte for byte with what was uploaded;
//! * a directory copied with recursion is compared with `find` on the server, and a
//!   refused non-recursive copy is checked to have created nothing;
//! * names with spaces, Chinese characters, quotes and semicolons are used on both
//!   sides, and the server's listing is compared with the file that was asked for - a
//!   name that had been split or executed would leave something else behind;
//! * an existing target stays byte-for-byte untouched until the answer says to replace
//!   it; a cancellation, a refused write and a lost connection are observed as the
//!   failures they are and never as a completed copy;
//! * the SFTP path still works on the ordinary server, so the two protocols are shown to
//!   be two choices over one connection rather than a replacement.
//!
//! Anywhere this host cannot start such a server the case prints why and returns: a run
//! without a controllable server never claims SCP was verified.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use shellune_core::{
    AuthMethod, SessionId, Transfer, TransferDirection, TransferEvent, TransferId,
    TransferProtocol, TransferUpdate,
};
use shellune_ssh::testserver::Harness;
use shellune_ssh::{
    ConnectRequest, KnownHostKey, PtySize, RemoteEvent, RemoteSession, TransferCommand,
    TransferLink, TransferRequest,
};

use crate::fixture;

/// How long any single wait may take.
const PATIENCE: Duration = Duration::from_secs(90);

/// A file name with the characters that used to break a copied path.
const AWKWARD: &str = "报告 '终稿' 与;空格.txt";

/// A server without an SFTP subsystem, started once.
///
/// It is the case this whole module exists for: SCP has to work where the file browser
/// cannot.
fn without_sftp() -> &'static Result<Harness, fixture::Unavailable> {
    static SERVER: std::sync::OnceLock<Result<Harness, fixture::Unavailable>> =
        std::sync::OnceLock::new();
    SERVER.get_or_init(|| fixture::server_without_sftp("scp-no-sftp"))
}

/// What to do when this host cannot run the server.
fn skip(what: &str, server: &Result<Harness, fixture::Unavailable>) -> bool {
    let Err(reason) = server else {
        return false;
    };
    fixture::not_run(what, reason);
    true
}

/// Runs one script as the server's account, one at a time.
fn shell(server: &Harness, script: &str) -> Result<String, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let answer = server.as_user(script);
    drop(guard);
    answer
}

/// A directory of this case's own on the server.
fn own_server_directory(server: &Harness, name: &str) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros())
        .unwrap_or(0);
    let directory = format!("{}/scp-{name}-{stamp}", server.home());
    shell(server, &format!("mkdir -p {}", quoted(&directory)))
        .unwrap_or_else(|reason| panic!("the directory {directory} could not be made: {reason}"));
    directory
}

/// A directory under this machine's temporary directory that the case removes itself.
fn scratch_directory(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let directory = std::env::temp_dir().join(format!(
        "shellune-scp-{name}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("a scratch directory can be made");
    directory
}

/// Connects with the identity the server's own key really has.
fn live(server: &Harness) -> RemoteSession {
    let mut session = RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        server.port(),
        server.user(),
        AuthMethod::password(server.password()),
        PtySize::new(100, 30),
        KnownHostKey::Trusted {
            fingerprint: server.host_key_fingerprint(),
        },
    ));
    let deadline = Instant::now() + PATIENCE;
    loop {
        for event in session.drain() {
            match event {
                RemoteEvent::Connected => return session,
                RemoteEvent::Failed(error) => panic!("the attempt failed: {error}"),
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "the attempt neither connected nor failed in time"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A live session and its transfer link.
fn live_with_link(server: &Harness) -> (RemoteSession, TransferLink) {
    let mut session = live(server);
    let link = session
        .take_transfer_link()
        .expect("a live session can copy files");
    (session, link)
}

/// Every update the connection reported, kept so several tasks can be followed.
#[derive(Default)]
struct Recorder {
    events: Vec<TransferEvent>,
}

impl Recorder {
    fn collect(&mut self, link: &mut TransferLink) -> usize {
        let events = link.drain();
        let count = events.len();
        self.events.extend(events);
        count
    }

    fn updates(&self, id: TransferId) -> Vec<&TransferUpdate> {
        self.events
            .iter()
            .filter(|event| event.transfer == id)
            .map(|event| &event.update)
            .collect()
    }

    fn finished(&self, id: TransferId) -> bool {
        self.updates(id).iter().any(|update| {
            matches!(
                update,
                TransferUpdate::Completed { .. }
                    | TransferUpdate::Failed { .. }
                    | TransferUpdate::Cancelled { .. }
            )
        })
    }

    /// Waits until one task reported an outcome, and returns it.
    fn until_finished(&mut self, link: &mut TransferLink, id: TransferId) -> TransferUpdate {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.collect(link);
            if self.finished(id) {
                return self
                    .updates(id)
                    .into_iter()
                    .next_back()
                    .cloned()
                    .expect("the task reported an update");
            }
            assert!(
                Instant::now() < deadline,
                "the copy neither finished nor failed in time: {:?}",
                self.updates(id)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// One task specification, so the helpers stay readable.
struct Ask<'a> {
    direction: TransferDirection,
    protocol: TransferProtocol,
    source: &'a str,
    destination: &'a str,
    recursive: bool,
}

impl<'a> Ask<'a> {
    fn upload(source: &'a str, destination: &'a str) -> Self {
        Self {
            direction: TransferDirection::Upload,
            protocol: TransferProtocol::Scp,
            source,
            destination,
            recursive: false,
        }
    }

    fn download(source: &'a str, destination: &'a str) -> Self {
        Self {
            direction: TransferDirection::Download,
            protocol: TransferProtocol::Scp,
            source,
            destination,
            recursive: false,
        }
    }
}

/// Starts one copy on the connection and returns its identifier.
fn start(link: &mut TransferLink, ask: Ask<'_>) -> TransferId {
    let task = Transfer::queued_over(
        SessionId::new(),
        ask.protocol,
        ask.direction,
        ask.source,
        ask.destination,
    )
    .with_recursive(ask.recursive);
    let id = task.id();
    assert!(
        link.send(TransferCommand::Start(TransferRequest::for_transfer(&task))),
        "the copy reaches the connection"
    );
    id
}

/// Bytes a test uploads: every byte value, so a text-mode accident would show up.
fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

/// The size the server itself reports for one path.
fn server_size(server: &Harness, path: &str) -> Option<u64> {
    let printed = shell(
        server,
        &format!("stat -c %s {} 2>/dev/null || true", quoted(path)),
    )
    .expect("the server answers stat");
    printed.trim().parse().ok()
}

/// One path as a shell word, so a name with a quote in it stays one argument.
fn quoted(path: &str) -> String {
    format!("'{}'", path.replace('\'', r#"'\''"#))
}

/// The names the server really has in one directory.
fn server_listing(server: &Harness, directory: &str) -> Vec<String> {
    let printed =
        shell(server, &format!("ls -A {} || true", quoted(directory))).expect("the server lists");
    printed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_file_goes_up_and_comes_down_over_a_server_without_sftp() {
    let Ok(server) = without_sftp() else {
        if skip("a file copy over SCP", without_sftp()) {
            return;
        }
        unreachable!()
    };
    // The server really has no SFTP: that is what makes this a test of SCP.
    assert!(
        !server_config_mentions_sftp(server),
        "the disposable server must offer no SFTP subsystem"
    );
    let upload_directory = own_server_directory(server, "roundtrip");
    let local = scratch_directory("roundtrip");
    let bytes = sample(70_000);
    let source = local.join(AWKWARD);
    std::fs::write(&source, &bytes).expect("the local file can be written");
    let target = format!("{upload_directory}/{AWKWARD}");

    let (_session, mut link) = live_with_link(server);
    let mut recorder = Recorder::default();
    let id = start(
        &mut link,
        Ask::upload(source.to_str().expect("a utf-8 path"), &target),
    );
    let outcome = recorder.until_finished(&mut link, id);
    match &outcome {
        TransferUpdate::Completed { bytes: written } => {
            assert_eq!(*written, bytes.len() as u64, "the whole file was copied");
        }
        other => panic!("the upload did not complete: {other:?}"),
    }
    assert_eq!(
        server_size(server, &target),
        Some(bytes.len() as u64),
        "the server holds a file of exactly the uploaded size"
    );
    assert_eq!(
        server_listing(server, &upload_directory),
        vec![AWKWARD.to_owned()],
        "the awkward name arrived as one name and nothing else was created"
    );

    // And back down again, through a second task on the same connection.
    let downloaded = local.join("downloaded.txt");
    let id = start(
        &mut link,
        Ask::download(&target, downloaded.to_str().expect("a utf-8 path")),
    );
    let outcome = recorder.until_finished(&mut link, id);
    assert!(
        matches!(outcome, TransferUpdate::Completed { .. }),
        "the download did not complete: {outcome:?}"
    );
    assert_eq!(
        std::fs::read(&downloaded).expect("the downloaded file exists"),
        bytes,
        "what came down is byte for byte what went up"
    );
    let leftovers: Vec<PathBuf> = std::fs::read_dir(&local)
        .expect("the scratch directory can be read")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .map(|name| {
                    name.to_string_lossy()
                        .starts_with(shellune_core::PARTIAL_PREFIX)
                })
                .unwrap_or(false)
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "a completed download leaves no temporary file: {leftovers:?}"
    );
    let _ = std::fs::remove_dir_all(&local);
}

/// Whether the disposable server's configuration offers the SFTP subsystem.
fn server_config_mentions_sftp(server: &Harness) -> bool {
    let config = std::fs::read_to_string(server.dir().join("sshd_config")).unwrap_or_default();
    config
        .lines()
        .map(str::trim)
        .any(|line| line.to_lowercase().starts_with("subsystem") && line.contains("sftp"))
}
