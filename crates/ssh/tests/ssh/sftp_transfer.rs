//! Uploading and downloading over the shell's own connection (R7, R10, R17), against the
//! disposable OpenSSH server from scripts/ssh-test-server.sh.
//!
//! An interrupted upload resumes from its verified prefix, and a recursive copy does not
//! follow a symlink standing where a directory should go. Each case works in a directory
//! of its own, because the tests run in parallel on one server.
//!
//! Where this host cannot start such a server the test prints why and returns: such a run
//! verified no transfer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use shellune_core::{
    AuthMethod, ResumeHint, TransferDirection, TransferEvent, TransferId, TransferProtocol,
    TransferUpdate,
};
#[cfg(unix)]
use shellune_core::{OverwriteChoice, TransferFailure};
use shellune_ssh::testserver::Harness;
use shellune_ssh::{
    ConnectRequest, KnownHostKey, PtySize, RemoteEvent, RemoteSession, TransferCommand,
    TransferLink, TransferRequest,
};

use crate::fixture;

/// How long any single wait may take.
const PATIENCE: Duration = Duration::from_secs(90);

/// The server the ordinary cases share, started once.
fn shared() -> &'static Result<Harness, fixture::Unavailable> {
    static SERVER: std::sync::OnceLock<Result<Harness, fixture::Unavailable>> =
        std::sync::OnceLock::new();
    SERVER.get_or_init(|| fixture::server("transfer"))
}

/// What to do when this host cannot run the server.
fn skip(what: &str) -> bool {
    let Err(reason) = shared() else {
        return false;
    };
    fixture::not_run(what, reason);
    true
}

/// Runs one script as the server's account, one at a time.
///
/// The harness writes its script to a single file per server, so two calls at once would
/// run each other's commands. The cases run in parallel, so every call is serialized
/// here: a test's own fixtures and listings are then really its own.
fn shell(server: &Harness, script: &str) -> Result<String, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let answer = server.as_user(script);
    drop(guard);
    answer
}

/// A directory of this case's own, created as the account the tests log in as.
fn own_directory(server: &Harness, name: &str) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_micros())
        .unwrap_or(0);
    let directory = format!("{}/files-{name}-{stamp}", server.home());
    shell(server, &format!("mkdir -p '{directory}'"))
        .unwrap_or_else(|reason| panic!("the directory {directory} could not be made: {reason}"));
    directory
}

/// Connects with the identity the server's own key really has.
fn connect(server: &Harness) -> RemoteSession {
    RemoteSession::connect(ConnectRequest::new(
        "127.0.0.1",
        server.port(),
        server.user(),
        AuthMethod::password(server.password()),
        PtySize::new(100, 30),
        KnownHostKey::Trusted {
            fingerprint: server.host_key_fingerprint(),
        },
    ))
}

/// Connects and waits until the remote shell really runs.
fn live(server: &Harness) -> RemoteSession {
    let mut session = connect(server);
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
        .expect("a live session can move files");
    (session, link)
}

/// Every update the connection reported, kept so several tasks can be followed at once.
#[derive(Default)]
struct Recorder {
    events: Vec<TransferEvent>,
}

impl Recorder {
    /// Takes everything the connection reported since the last call.
    fn collect(&mut self, link: &mut TransferLink) -> usize {
        let events = link.drain();
        let count = events.len();
        self.events.extend(events);
        count
    }

    /// Every update of one task, in order.
    fn updates(&self, id: TransferId) -> Vec<&TransferUpdate> {
        self.events
            .iter()
            .filter(|event| event.transfer == id)
            .map(|event| &event.update)
            .collect()
    }

    /// Whether one task reported a finished outcome.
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

    /// Whether one task was asked about an existing target.
    #[cfg(unix)]
    fn asked(&self, id: TransferId) -> bool {
        self.updates(id)
            .iter()
            .any(|update| matches!(update, TransferUpdate::TargetExists { .. }))
    }

    /// Waits until one task finished, and returns the update it finished with.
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
                "the transfer neither finished nor failed in time: {:?}",
                self.updates(id)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until one task was asked about an existing target.
    #[cfg(unix)]
    fn until_asked(&mut self, link: &mut TransferLink, id: TransferId) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.collect(link);
            if self.asked(id) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the existing target was never reported: {:?}",
                self.updates(id)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until one task reported a checkpoint that is still short of `total`.
    fn until_partial_checkpoint(
        &mut self,
        link: &mut TransferLink,
        id: TransferId,
        total: u64,
    ) -> ResumeHint {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.collect(link);
            let found = self
                .updates(id)
                .into_iter()
                .rev()
                .find_map(|update| match update {
                    TransferUpdate::Checkpoint(hint) if hint.offset > 0 && hint.offset < total => {
                        Some(hint.clone())
                    }
                    _ => None,
                });
            if let Some(hint) = found {
                return hint;
            }
            assert!(
                !self.finished(id),
                "the transfer finished before a partial checkpoint: {:?}",
                self.updates(id)
            );
            assert!(
                Instant::now() < deadline,
                "no partial checkpoint arrived: {:?}",
                self.updates(id)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Starts one transfer on the connection and returns its identifier.
fn start(
    link: &mut TransferLink,
    direction: TransferDirection,
    source: &str,
    destination: &str,
) -> TransferId {
    start_from(link, direction, source, destination, None)
}

/// Starts one transfer, optionally from a checkpoint the worker must re-check.
fn start_from(
    link: &mut TransferLink,
    direction: TransferDirection,
    source: &str,
    destination: &str,
    resume: Option<ResumeHint>,
) -> TransferId {
    let id = TransferId::new();
    assert!(
        link.send(TransferCommand::Start(TransferRequest {
            transfer: id,
            direction,
            source: source.to_owned(),
            destination: destination.to_owned(),
            resume,
            // This file is about the SFTP path; the SCP protocol has its own binary.
            protocol: TransferProtocol::Sftp,
            recursive: false,
        })),
        "the transfer reaches the connection"
    );
    id
}

/// Asks for a decision about an existing target.
#[cfg(unix)]
fn decide(link: &mut TransferLink, id: TransferId, choice: OverwriteChoice) {
    assert!(
        link.send(TransferCommand::Decide {
            transfer: id,
            choice
        }),
        "the decision reaches the connection"
    );
}

/// Asks one task to stop.
fn cancel(link: &mut TransferLink, id: TransferId) {
    assert!(
        link.send(TransferCommand::Cancel { transfer: id }),
        "the cancellation reaches the connection"
    );
}

/// Bytes a test sends: every byte value, so a text-mode accident would show up.
fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

/// A directory under this platform's temporary directory that the test removes itself.
fn scratch_directory(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let directory = std::env::temp_dir().join(format!(
        "shellune-transfer-{name}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("a scratch directory can be made");
    directory
}

/// Writes a local file and returns its path.
fn local_file(directory: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, bytes).expect("the local file can be written");
    path
}

/// The names the server really has in one directory.
fn server_listing(server: &Harness, directory: &str) -> Vec<String> {
    let printed = shell(server, &format!("ls -A '{directory}' || true"))
        .expect("the server lists the directory");
    printed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The size the server itself reports for one path.
fn server_size(server: &Harness, path: &str) -> Option<u64> {
    let printed = shell(server, &format!("stat -c %s '{path}' 2>/dev/null || true"))
        .expect("the server answers stat");
    printed.trim().parse().ok()
}

/// Whether a listing holds a temporary file of the transfer worker.
fn has_partial(listing: &[String]) -> bool {
    listing.iter().any(|name| name.contains(".shellune-part-"))
}

/// An upload cancelled after a confirmed prefix, with the target still absent.
struct HeldUpload {
    directory: String,
    remote: String,
    local: PathBuf,
    scratch: PathBuf,
    bytes: Vec<u8>,
    hint: ResumeHint,
}

/// Uploads until a checkpoint exists, then cancels. The target must not exist.
fn hold_upload(
    server: &Harness,
    link: &mut TransferLink,
    name: &str,
    len: usize,
) -> (Recorder, HeldUpload) {
    let directory = own_directory(server, name);
    let remote = format!("{directory}/{name}.bin");
    let bytes = sample(len);
    let scratch = scratch_directory(name);
    let local = local_file(&scratch, &format!("{name}.bin"), &bytes);
    let mut recorder = Recorder::default();
    let id = start(
        link,
        TransferDirection::Upload,
        local.to_string_lossy().as_ref(),
        &remote,
    );
    recorder.until_partial_checkpoint(link, id, bytes.len() as u64);
    cancel(link, id);
    let held = match recorder.until_finished(link, id) {
        TransferUpdate::Cancelled { residue, resume } => {
            let hint = resume.expect("a confirmed prefix is kept with its checkpoint");
            let partial = residue.expect("the partial file is named");
            assert!(hint.offset > 0, "the checkpoint names real bytes");
            assert!(
                hint.offset < bytes.len() as u64,
                "the cancel landed before the whole file was confirmed"
            );
            assert!(
                server_size(server, &remote).is_none(),
                "cancelling does not create the target"
            );
            let partial_size = server_size(server, &partial);
            assert!(
                partial_size.is_some_and(|size| size >= hint.offset && size < bytes.len() as u64),
                "the partial file holds the confirmed prefix and not the finished target: {partial_size:?}"
            );
            assert!(
                !recorder
                    .updates(id)
                    .iter()
                    .any(|update| matches!(update, TransferUpdate::Completed { .. })),
                "a cancelled upload is not completed"
            );
            HeldUpload {
                directory,
                remote,
                local,
                scratch,
                bytes,
                hint,
            }
        }
        other => panic!("a cancelled upload must end cancelled: {other:?}"),
    };
    (recorder, held)
}

/// The first progress a task reported, which is the offset a resume must start from.
fn first_progress(recorder: &Recorder, id: TransferId) -> Option<u64> {
    recorder
        .updates(id)
        .into_iter()
        .find_map(|update| match update {
            TransferUpdate::Progress { transferred, .. } => Some(*transferred),
            _ => None,
        })
}

/// Reads a remote file back through a download and returns the bytes.
fn read_back(
    link: &mut TransferLink,
    recorder: &mut Recorder,
    remote: &str,
    name: &str,
) -> Vec<u8> {
    let directory = scratch_directory(name);
    let back = directory.join("back.bin");
    let id = start(
        link,
        TransferDirection::Download,
        remote,
        back.to_string_lossy().as_ref(),
    );
    match recorder.until_finished(link, id) {
        TransferUpdate::Completed { .. } => {}
        other => panic!("the read-back download did not complete: {other:?}"),
    }
    let bytes = std::fs::read(&back).expect("the downloaded file exists");
    let _ = std::fs::remove_dir_all(&directory);
    bytes
}

#[test]
fn a_verified_prefix_resumes_from_its_offset_and_the_finished_file_matches() {
    if skip("resuming an upload") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let (mut session, mut link) = live_with_link(server);
    let (mut recorder, held) = hold_upload(server, &mut link, "resume", 16 * 1024 * 1024);
    let offset = held.hint.offset;

    let id = start_from(
        &mut link,
        TransferDirection::Upload,
        held.local.to_string_lossy().as_ref(),
        &held.remote,
        Some(held.hint.clone()),
    );
    match recorder.until_finished(&mut link, id) {
        TransferUpdate::Completed { bytes } => {
            assert_eq!(bytes, held.bytes.len() as u64);
        }
        other => panic!("the resumed upload did not complete: {other:?}"),
    }
    assert_eq!(
        first_progress(&recorder, id),
        Some(offset),
        "the first progress is the confirmed offset, not zero and not a guess"
    );
    assert!(
        recorder.updates(id).iter().all(|update| match update {
            TransferUpdate::Progress { transferred, .. } => *transferred >= offset,
            TransferUpdate::Completed { bytes } => *bytes == held.bytes.len() as u64,
            _ => true,
        }),
        "progress never goes backwards and completion is the whole file: {:?}",
        recorder.updates(id)
    );
    assert_eq!(
        server_size(server, &held.remote),
        Some(held.bytes.len() as u64)
    );
    assert!(
        !has_partial(&server_listing(server, &held.directory)),
        "the temporary file was renamed onto the target"
    );
    assert_eq!(
        read_back(&mut link, &mut recorder, &held.remote, "resume-back"),
        held.bytes,
        "the target holds the bytes that were uploaded"
    );
    assert!(
        !Path::new(&held.hint.record).exists(),
        "a finished resume removes its checkpoint"
    );
    session.close();
    let _ = shell(server, &format!("rm -rf '{}'", held.directory));
    let _ = std::fs::remove_dir_all(&held.scratch);
}

#[cfg(unix)]
fn start_recursive_sftp(
    link: &mut TransferLink,
    direction: TransferDirection,
    source: &str,
    destination: &str,
) -> TransferId {
    let id = TransferId::new();
    assert!(
        link.send(TransferCommand::Start(TransferRequest {
            transfer: id,
            direction,
            source: source.to_owned(),
            destination: destination.to_owned(),
            resume: None,
            protocol: TransferProtocol::Sftp,
            recursive: true,
        })),
        "recursive SFTP transfer reaches the connection"
    );
    id
}

#[cfg(unix)]
#[test]
fn sftp_recursive_directory_transfer_does_not_traverse_target_symlink_conflicts() {
    use std::os::unix::fs::symlink;

    if skip("SFTP recursive target symlink escape boundary") {
        return;
    }
    let server = shared().as_ref().expect("a server");
    let remote_base = own_directory(server, "sftp-dir-escape");
    let (mut session, mut link) = live_with_link(server);
    let mut recorder = Recorder::default();

    // 1. Upload: remote target directory already contains `escape -> <outside_dir>`.
    // Uploading a tree containing `escape/nested/pwn.txt` and `safe/ok.txt` MUST NOT
    // create `nested` or write `pwn.txt` inside `<outside_dir>`.
    let remote_outside = format!("{remote_base}/remote-outside");
    let remote_target = format!("{remote_base}/upload-target");
    shell(
        server,
        &format!(
            "set -e
mkdir -p '{remote_outside}' '{remote_target}'
printf 'untouched' > '{remote_outside}/sentinel.txt'
ln -s '{remote_outside}' '{remote_target}/escape'"
        ),
    )
    .expect("prepare remote symlink conflict");

    let up_src_scratch = scratch_directory("sftp-escape-up-src");
    let up_src = up_src_scratch.join("tree");
    std::fs::create_dir_all(up_src.join("escape/nested")).expect("create escape/nested");
    std::fs::create_dir_all(up_src.join("safe")).expect("create safe");
    std::fs::write(up_src.join("escape/sentinel.txt"), b"OVERWRITTEN").expect("write sentinel");
    std::fs::write(up_src.join("escape/nested/pwn.txt"), b"ESCAPED").expect("write pwn");
    std::fs::write(up_src.join("safe/ok.txt"), b"safe-ok").expect("write safe");

    let up = start_recursive_sftp(
        &mut link,
        TransferDirection::Upload,
        up_src.to_string_lossy().as_ref(),
        &remote_target,
    );
    recorder.until_asked(&mut link, up);
    decide(&mut link, up, OverwriteChoice::Replace);
    match recorder.until_finished(&mut link, up) {
        TransferUpdate::Failed {
            failure: TransferFailure::Refused { reason },
            ..
        } => {
            assert!(
                reason.contains("escape") && reason.contains("not a directory"),
                "upload conflict must be reported explicitly: {reason}"
            );
        }
        other => panic!("upload onto symlink conflict must fail explicitly, got {other:?}"),
    }
    assert_eq!(
        server_listing(server, &remote_outside),
        vec!["sentinel.txt".to_owned()],
        "remote outside directory must receive no subdirectories or escaped files"
    );
    let sentinel = shell(server, &format!("cat '{remote_outside}/sentinel.txt'"))
        .expect("read remote sentinel");
    assert_eq!(
        sentinel, "untouched",
        "existing file in remote outside directory must not be overwritten"
    );
    assert_eq!(
        server_size(server, &format!("{remote_target}/safe/ok.txt")),
        Some(7),
        "unaffected sibling directory still transfers cleanly"
    );

    // 2. Download: local target directory already contains `escape -> <local_outside>`.
    // Downloading a remote tree containing `escape/nested/pwn.txt` and `safe/ok.txt`
    // MUST NOT create `nested` or overwrite files inside `<local_outside>`.
    let remote_dl_src = format!("{remote_base}/dl-src");
    shell(
        server,
        &format!(
            "set -e
mkdir -p '{remote_dl_src}/escape/nested' '{remote_dl_src}/safe'
printf 'OVERWRITTEN' > '{remote_dl_src}/escape/sentinel.txt'
printf 'ESCAPED' > '{remote_dl_src}/escape/nested/pwn.txt'
printf 'safe-dl' > '{remote_dl_src}/safe/ok.txt'"
        ),
    )
    .expect("prepare remote download source");

    let dl_scratch = scratch_directory("sftp-escape-dl");
    let local_outside = dl_scratch.join("local-outside");
    let local_target = dl_scratch.join("download-target");
    std::fs::create_dir_all(&local_outside).expect("create local outside");
    std::fs::create_dir_all(&local_target).expect("create local target");
    std::fs::write(local_outside.join("sentinel.txt"), b"untouched").expect("write local sentinel");
    symlink(&local_outside, local_target.join("escape")).expect("create local symlink conflict");

    let down = start_recursive_sftp(
        &mut link,
        TransferDirection::Download,
        &remote_dl_src,
        local_target.to_string_lossy().as_ref(),
    );
    recorder.until_asked(&mut link, down);
    decide(&mut link, down, OverwriteChoice::Replace);
    match recorder.until_finished(&mut link, down) {
        TransferUpdate::Failed {
            failure: TransferFailure::Refused { reason },
            ..
        } => {
            assert!(
                reason.contains("escape") && reason.contains("not a directory"),
                "download conflict must be reported explicitly: {reason}"
            );
        }
        other => panic!("download onto symlink conflict must fail explicitly, got {other:?}"),
    }
    assert!(
        !local_outside.join("nested").exists(),
        "local outside directory must not have nested directories created"
    );
    assert_eq!(
        std::fs::read(local_outside.join("sentinel.txt")).expect("read local sentinel"),
        b"untouched",
        "existing file in local outside directory must not be overwritten"
    );
    assert_eq!(
        std::fs::read(local_target.join("safe/ok.txt")).expect("read safe downloaded file"),
        b"safe-dl"
    );

    // 3. The same connection browses a directory with owner/group metadata, applies a
    // recursive chmod, and reports paths it could not reach.
    let mut files = session
        .take_file_link()
        .expect("a live session has a file link");
    shell(
        server,
        &format!(
            "set -e
mkdir -p '{remote_base}/chmod-tree/sub'
printf 'x' > '{remote_base}/chmod-tree/sub/leaf.txt'
chmod 755 '{remote_base}/chmod-tree' '{remote_base}/chmod-tree/sub'
chmod 644 '{remote_base}/chmod-tree/sub/leaf.txt'"
        ),
    )
    .expect("prepare remote chmod tree");
    let wait = |files: &mut shellune_ssh::FileLink, request: u64| {
        let deadline = Instant::now() + PATIENCE;
        loop {
            for response in files.drain() {
                if response.request() == request {
                    return response;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the SFTP browser did not answer request {request}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    assert!(files.send(shellune_core::BrowseRequest::List {
        request: 1,
        path: remote_base.clone(),
    }));
    let browsed = wait(&mut files, 1);
    let entries = match browsed {
        shellune_core::BrowseResponse::Listed { entries, .. } => entries,
        other => panic!("the directory listing failed: {other:?}"),
    };
    let tree = entries
        .iter()
        .find(|entry| entry.name() == "chmod-tree")
        .expect("the chmod directory is listed");
    assert!(
        tree.owner().is_some() && tree.group().is_some(),
        "the listing carries the owner and group the server reported: {tree:?}"
    );
    assert_eq!(tree.permissions(), Some(0o755));
    assert!(files.send(shellune_core::BrowseRequest::SetPermissions {
        request: 2,
        paths: vec![format!("{remote_base}/chmod-tree")],
        mode: 0o750,
        recursive: true,
    }));
    let changed = match wait(&mut files, 2) {
        shellune_core::BrowseResponse::Changed { outcome, .. } => outcome,
        other => panic!("the recursive chmod failed: {other:?}"),
    };
    assert!(changed.succeeded(), "{changed:?}");
    assert_eq!(changed.changed(), 3, "directory, subdirectory and file");
    let modes = shell(
        server,
        &format!(
            "stat -c %a '{remote_base}/chmod-tree' '{remote_base}/chmod-tree/sub' '{remote_base}/chmod-tree/sub/leaf.txt'"
        ),
    )
    .expect("read remote modes");
    assert_eq!(
        modes.split_whitespace().collect::<Vec<_>>(),
        ["750", "750", "750"]
    );
    assert!(files.send(shellune_core::BrowseRequest::SetPermissions {
        request: 3,
        paths: vec![format!("{remote_base}/missing-tree")],
        mode: 0o750,
        recursive: true,
    }));
    let missing = match wait(&mut files, 3) {
        shellune_core::BrowseResponse::Changed { outcome, .. } => outcome,
        other => panic!("the refused chmod was not reported: {other:?}"),
    };
    assert!(!missing.succeeded());
    assert!(
        missing.first_failure().is_some(),
        "a missing path keeps its reason"
    );

    session.close();
    let _ = shell(server, &format!("rm -rf '{remote_base}'"));
    let _ = std::fs::remove_dir_all(&up_src_scratch);
    let _ = std::fs::remove_dir_all(&dl_scratch);
}
