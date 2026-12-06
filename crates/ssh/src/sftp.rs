//! Browsing directories over the connection the terminal already authenticated (R9).
//!
//! The file view must not ask for a password a second time and must not disturb the
//! shell, so the SFTP work runs on the session's own connection:
//!
//! * the shell loop owns the connection handle, so it is the only place that can
//!   open a channel; it answers a request by opening an SFTP subsystem channel and
//!   handing it over;
//! * the browser then runs in its own task, which owns the SFTP session and the
//!   requests, so a slow directory read never stops the terminal from reading or
//!   writing;
//! * a failure is reported as the answer to the request that caused it, with the
//!   kind of failure the user can act on. Nothing here changes the state of the
//!   terminal: an SFTP channel that could not be opened says nothing about whether
//!   the shell is still alive.
//!
//! Requests and answers are the domain values from shellune-core, which is what lets
//! the browser's state machine be tested without a server at all.

use std::path::PathBuf;

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, SftpSession};
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use shellune_core::{
    BrowseFailure, BrowseRequest, BrowseResponse, DirEntry, DirectoryListing, FileKind,
    MutationAction, MutationOutcome, MutationStep, is_single_name, join_path,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::session::Command;

/// Chunk size for temp-file download/upload operations (64 KiB).
const FILE_OP_CHUNK: usize = 64 * 1024;

/// The subsystem name a directory listing needs.
pub const SFTP_SUBSYSTEM: &str = "sftp";

/// How long one SFTP request may take before the browser gives up on it.
///
/// It also bounds the opening handshake, which is why a server that has no SFTP
/// subsystem at all answers "no SFTP" within this time: russh reports the subsystem
/// request as sent without waiting for the server's decision, so the refusal is only
/// visible as a handshake that never arrives.
pub const REQUEST_TIMEOUT_SECS: u64 = 10;

/// Why the shell loop could not hand over an SFTP channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChannelFailure {
    /// The server accepted the connection but has no SFTP subsystem.
    Unavailable {
        /// What the server or the protocol said.
        reason: String,
    },
    /// The connection could not carry the request at all.
    Lost {
        /// What the transport said.
        reason: String,
    },
}

/// Snapshot of a remote file's size, mtime, and permissions used for conflict checks (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFileMeta {
    /// File size in bytes.
    pub size: u64,
    /// Last-modified time in Unix seconds, when reported by the server.
    pub modified_unix: Option<u64>,
    /// POSIX permission bits (`mode & 0o7777`), when reported by the server.
    pub permissions: Option<u32>,
}

/// Returns `true` when the remote file's size or mtime differs from the snapshot
/// taken before editing (R9).
#[must_use]
pub fn remote_file_changed(expected: &RemoteFileMeta, actual: &RemoteFileMeta) -> bool {
    expected.size != actual.size || expected.modified_unix != actual.modified_unix
}

/// High-level SFTP file creation and external-edit temp-file operations (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOpRequest {
    /// Creates a new empty regular file inside `directory` without clobbering existing entries.
    CreateEmptyFile {
        /// Request identifier echoed in the response.
        request: u64,
        /// Remote parent directory.
        directory: String,
        /// Single file name (must not contain path separators).
        name: String,
    },
    /// Downloads a remote file to a controlled local temp path and captures its metadata snapshot.
    DownloadToTemp {
        /// Request identifier echoed in the response.
        request: u64,
        /// Remote file path to read.
        remote_path: String,
        /// Local temp file destination path.
        local_temp_path: PathBuf,
        /// Optional maximum byte limit (e.g. for preview/external edit safety).
        max_bytes: Option<u64>,
    },
    /// Uploads an edited local temp file back to `remote_path`, guarding against concurrent
    /// remote edits via `(size, modified_unix)` comparison unless `force` is `true`.
    UploadFromTemp {
        /// Request identifier echoed in the response.
        request: u64,
        /// Local edited temp file path.
        local_temp_path: PathBuf,
        /// Remote destination path.
        remote_path: String,
        /// Snapshot recorded when the file was downloaded.
        expected: RemoteFileMeta,
        /// When `true`, bypasses the mtime/size conflict check after user confirmation.
        force: bool,
    },
}

impl FileOpRequest {
    /// Request identifier echoed by the matching [`FileOpResponse`].
    #[must_use]
    pub const fn request(&self) -> u64 {
        match self {
            Self::CreateEmptyFile { request, .. }
            | Self::DownloadToTemp { request, .. }
            | Self::UploadFromTemp { request, .. } => *request,
        }
    }
}

/// Answer to one [`FileOpRequest`] (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOpResponse {
    /// A new empty file was created at `path`.
    EmptyFileCreated {
        /// Request identifier.
        request: u64,
        /// Full remote path of the created file.
        path: String,
    },
    /// The remote file was downloaded to `local_temp_path` with snapshot `meta`.
    DownloadedToTemp {
        /// Request identifier.
        request: u64,
        /// Remote path that was downloaded.
        remote_path: String,
        /// Local temp path written.
        local_temp_path: PathBuf,
        /// Remote metadata snapshot for conflict checking on upload-back.
        meta: RemoteFileMeta,
    },
    /// The edited temp file was uploaded back to `remote_path`; `meta` is the refreshed snapshot.
    UploadedFromTemp {
        /// Request identifier.
        request: u64,
        /// Remote path updated.
        remote_path: String,
        /// Refreshed remote metadata after upload.
        meta: RemoteFileMeta,
    },
    /// Upload-back was aborted because the remote file changed since download.
    Conflict {
        /// Request identifier.
        request: u64,
        /// Remote path that changed.
        remote_path: String,
        /// Metadata snapshot recorded when editing began.
        expected: RemoteFileMeta,
        /// Current remote metadata observed before upload.
        actual: RemoteFileMeta,
    },
    /// The operation failed without completing.
    Failed {
        /// Request identifier.
        request: u64,
        /// Why the operation failed.
        failure: BrowseFailure,
    },
}

/// The connection thread's side of the file browser and SFTP file operations.
///
/// The session builds it before the connection exists, so the browser's channels are
/// in place whether or not a connection ever needs them.
pub(crate) struct Wiring {
    /// Requests the browser made.
    pub requests: UnboundedReceiver<BrowseRequest>,
    /// Where the answers go back to the browser.
    pub responses: UnboundedSender<BrowseResponse>,
    /// File-create and temp-edit requests.
    pub op_requests: UnboundedReceiver<FileOpRequest>,
    /// File-create and temp-edit responses.
    pub op_responses: UnboundedSender<FileOpResponse>,
}

/// Creates a connected `(FileLink, Wiring)` pair for one SSH connection.
pub(crate) fn channel() -> (FileLink, Wiring) {
    let (requests_tx, requests_rx) = unbounded_channel();
    let (responses_tx, responses_rx) = unbounded_channel();
    let (op_requests_tx, op_requests_rx) = unbounded_channel();
    let (op_responses_tx, op_responses_rx) = unbounded_channel();
    let link = FileLink {
        requests: requests_tx,
        responses: responses_rx,
        op_requests: op_requests_tx,
        op_responses: op_responses_rx,
        closed: false,
    };
    let wiring = Wiring {
        requests: requests_rx,
        responses: responses_tx,
        op_requests: op_requests_rx,
        op_responses: op_responses_tx,
    };
    (link, wiring)
}

/// The application's side of one browsable connection.
///
/// It is taken from the session before the terminal owns it, so the file view keeps
/// a way to ask for directories for as long as the connection lives, and a closed
/// link answers false instead of queueing a request nobody will serve.
pub struct FileLink {
    requests: UnboundedSender<BrowseRequest>,
    responses: UnboundedReceiver<BrowseResponse>,
    op_requests: UnboundedSender<FileOpRequest>,
    op_responses: UnboundedReceiver<FileOpResponse>,
    closed: bool,
}

impl FileLink {
    /// A link over the two channels the session created for it.
    #[cfg(test)]
    pub(crate) fn new(
        requests: UnboundedSender<BrowseRequest>,
        responses: UnboundedReceiver<BrowseResponse>,
    ) -> Self {
        let (op_requests, _op_req_rx) = unbounded_channel();
        let (_op_resp_tx, op_responses) = unbounded_channel();
        Self {
            requests,
            responses,
            op_requests,
            op_responses,
            closed: false,
        }
    }

    /// Asks for something, returning whether the request reached the connection.
    ///
    /// A request that could not be delivered is not silently dropped: the caller
    /// reports the connection as gone instead of waiting for an answer that will
    /// never come.
    pub fn send(&mut self, request: BrowseRequest) -> bool {
        if self.closed {
            return false;
        }
        if self.requests.send(request).is_err() {
            self.closed = true;
            return false;
        }
        true
    }

    /// Every answer that arrived since the last call.
    pub fn drain(&mut self) -> Vec<BrowseResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.responses.try_recv() {
            responses.push(response);
        }
        responses
    }

    /// Sends one [`FileOpRequest`] (`CreateEmptyFile`, `DownloadToTemp`, `UploadFromTemp`).
    pub fn send_op(&mut self, request: FileOpRequest) -> bool {
        if self.closed {
            return false;
        }
        if self.op_requests.send(request).is_err() {
            self.closed = true;
            return false;
        }
        true
    }

    /// Every [`FileOpResponse`] that arrived since the last call.
    pub fn drain_ops(&mut self) -> Vec<FileOpResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.op_responses.try_recv() {
            responses.push(response);
        }
        responses
    }

    /// Stops asking; used when the file view or its session is closed.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the link stopped accepting requests.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

/// Serves browse and file-operation requests until the connection ends.
///
/// The loop is deliberately separate from the terminal: while a directory is being
/// read the shell keeps reading and writing through its own channel, because both
/// are independent channels of the same connection.
pub(crate) async fn serve(wiring: Wiring, commands: UnboundedSender<Command>) {
    let Wiring {
        mut requests,
        responses,
        mut op_requests,
        op_responses,
    } = wiring;
    let mut session: Option<SftpSession> = None;
    let mut browse_open = true;
    let mut ops_open = true;
    while browse_open || ops_open {
        tokio::select! {
            request = requests.recv(), if browse_open => {
                let Some(request) = request else {
                    browse_open = false;
                    continue;
                };
                let number = request.request();
                let response = match answer(&mut session, &commands, request).await {
                    Ok(response) => response,
                    Err(failure) => BrowseResponse::Failed {
                        request: number,
                        failure,
                    },
                };
                if responses.send(response).is_err() {
                    browse_open = false;
                }
            }
            op = op_requests.recv(), if ops_open => {
                let Some(op) = op else {
                    ops_open = false;
                    continue;
                };
                let response = answer_op(&mut session, &commands, op).await;
                if op_responses.send(response).is_err() {
                    ops_open = false;
                }
            }
        }
    }
    if let Some(session) = session {
        let _ = session.close().await;
    }
}

async fn answer_op(
    session: &mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
    request: FileOpRequest,
) -> FileOpResponse {
    let number = request.request();
    let result = match request {
        FileOpRequest::CreateEmptyFile {
            directory, name, ..
        } => match open_session(session, commands).await {
            Ok(sftp) => create_empty_file(sftp, &directory, &name, number).await,
            Err(failure) => Err(failure),
        },
        FileOpRequest::DownloadToTemp {
            remote_path,
            local_temp_path,
            max_bytes,
            ..
        } => match open_session(session, commands).await {
            Ok(sftp) => {
                download_to_temp(sftp, remote_path, local_temp_path, max_bytes, number).await
            }
            Err(failure) => Err(failure),
        },
        FileOpRequest::UploadFromTemp {
            local_temp_path,
            remote_path,
            expected,
            force,
            ..
        } => match open_session(session, commands).await {
            Ok(sftp) => {
                upload_from_temp(sftp, local_temp_path, remote_path, expected, force, number).await
            }
            Err(failure) => Err(failure),
        },
    };
    if result
        .as_ref()
        .err()
        .is_some_and(BrowseFailure::is_connection_lost)
    {
        *session = None;
    }
    match result {
        Ok(response) => response,
        Err(failure) => FileOpResponse::Failed {
            request: number,
            failure,
        },
    }
}

async fn create_empty_file(
    session: &SftpSession,
    directory: &str,
    name: &str,
    request: u64,
) -> Result<FileOpResponse, BrowseFailure> {
    if !is_single_name(name) {
        return Err(BrowseFailure::Refused {
            reason: format!("invalid file name '{name}'"),
        });
    }
    let path = join_path(directory, name);
    match session.try_exists(&path).await {
        Ok(true) => return Err(BrowseFailure::AlreadyExists { path }),
        Ok(false) => {}
        Err(error) => return Err(describe(&error, &path)),
    }
    let mut file = session
        .open_with_flags(
            &path,
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
        )
        .await
        .map_err(|error| describe(&error, &path))?;
    let _ = file.shutdown().await;
    Ok(FileOpResponse::EmptyFileCreated { request, path })
}

fn meta_from_sftp(metadata: &russh_sftp::client::fs::Metadata) -> RemoteFileMeta {
    RemoteFileMeta {
        size: metadata.size.unwrap_or(0),
        modified_unix: metadata.mtime.map(u64::from),
        permissions: metadata.permissions.map(|mode| mode & 0o7777),
    }
}

async fn download_to_temp(
    session: &SftpSession,
    remote_path: String,
    local_temp_path: PathBuf,
    max_bytes: Option<u64>,
    request: u64,
) -> Result<FileOpResponse, BrowseFailure> {
    let metadata = session
        .metadata(&remote_path)
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    if metadata.is_dir() {
        return Err(BrowseFailure::Refused {
            reason: format!("{remote_path} is a directory"),
        });
    }
    let meta = meta_from_sftp(&metadata);
    if let Some(limit) = max_bytes
        && meta.size > limit
    {
        return Err(BrowseFailure::Refused {
            reason: format!(
                "{remote_path} ({} bytes) exceeds the limit of {limit} bytes",
                meta.size
            ),
        });
    }
    if let Some(parent) = local_temp_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("could not create temp directory: {error}"),
            })?;
    }
    let mut remote = session
        .open(&remote_path)
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    let mut local = tokio::fs::File::create(&local_temp_path)
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("could not create local temp file: {error}"),
        })?;
    let mut buf = vec![0u8; FILE_OP_CHUNK];
    let mut copied: u64 = 0;
    loop {
        let read = remote
            .read(&mut buf)
            .await
            .map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
        if read == 0 {
            break;
        }
        copied = copied.saturating_add(read as u64);
        if let Some(limit) = max_bytes
            && copied > limit
        {
            drop(local);
            let _ = tokio::fs::remove_file(&local_temp_path).await;
            return Err(BrowseFailure::Refused {
                reason: format!("{remote_path} exceeded the limit of {limit} bytes while reading"),
            });
        }
        local
            .write_all(&buf[..read])
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("failed writing local temp file: {error}"),
            })?;
    }
    local
        .flush()
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("failed flushing local temp file: {error}"),
        })?;
    Ok(FileOpResponse::DownloadedToTemp {
        request,
        remote_path,
        local_temp_path,
        meta,
    })
}

async fn upload_from_temp(
    session: &SftpSession,
    local_temp_path: PathBuf,
    remote_path: String,
    expected: RemoteFileMeta,
    force: bool,
    request: u64,
) -> Result<FileOpResponse, BrowseFailure> {
    let current = session
        .metadata(&remote_path)
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    if current.is_dir() {
        return Err(BrowseFailure::Refused {
            reason: format!("{remote_path} is a directory"),
        });
    }
    let actual = meta_from_sftp(&current);
    if !force && remote_file_changed(&expected, &actual) {
        return Ok(FileOpResponse::Conflict {
            request,
            remote_path,
            expected,
            actual,
        });
    }
    let mut local = tokio::fs::File::open(&local_temp_path)
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("could not read local temp file: {error}"),
        })?;
    let mut remote = session
        .open_with_flags(
            &remote_path,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        )
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    let mut buf = vec![0u8; FILE_OP_CHUNK];
    loop {
        let read = local
            .read(&mut buf)
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("failed reading local temp file: {error}"),
            })?;
        if read == 0 {
            break;
        }
        remote
            .write_all(&buf[..read])
            .await
            .map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
    }
    remote
        .flush()
        .await
        .map_err(|error| BrowseFailure::ConnectionLost {
            reason: error.to_string(),
        })?;
    let _ = remote.shutdown().await;
    drop(remote);

    let refreshed = session
        .metadata(&remote_path)
        .await
        .map(|meta| meta_from_sftp(&meta))
        .unwrap_or(actual);
    Ok(FileOpResponse::UploadedFromTemp {
        request,
        remote_path,
        meta: refreshed,
    })
}

/// What one answered request produced.
enum Answer {
    /// A directory was read.
    Listed(DirectoryListing),
    /// A change was attempted and reported path by path.
    Changed(MutationOutcome),
}

/// Answers one request, opening the SFTP session on first use.
///
/// A change and a listing differ in one respect that matters here: a listing
/// answers with one failure, while a change answers with a report - every path it
/// reached and every reason the server gave for the ones it did not. That is why a
/// failed delete of a non-empty directory is still an answer: the view must be able
/// to say which items went and which stayed.
async fn answer(
    session: &mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
    request: BrowseRequest,
) -> Result<BrowseResponse, BrowseFailure> {
    let number = request.request();
    let result = match request {
        BrowseRequest::Home { .. } => {
            let sftp = open_session(session, commands).await?;
            // The login directory is asked of the server rather than guessed from
            // the user name: only the server knows where the account starts.
            match canonicalize(sftp, ".").await {
                Ok(home) => read_directory(sftp, home).await.map(Answer::Listed),
                Err(failure) => Err(failure),
            }
        }
        BrowseRequest::List { path, .. } => {
            let sftp = open_session(session, commands).await?;
            read_directory(sftp, path).await.map(Answer::Listed)
        }
        BrowseRequest::CreateDirectory {
            directory, name, ..
        } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(
                create_directory(sftp, &directory, &name).await,
            ))
        }
        BrowseRequest::Rename { from, to, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(rename(sftp, from, to).await))
        }
        BrowseRequest::Delete { path, kind, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(delete(sftp, path, kind).await))
        }
        BrowseRequest::SetPermissions { path, mode, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(set_permissions(sftp, path, mode).await))
        }
    };

    // A session that could not be spoken to is dropped, so the next request opens a
    // fresh channel instead of repeating the same dead one. A refusal about the path
    // keeps the session: the connection is fine, the directory is not.
    if result
        .as_ref()
        .err()
        .is_some_and(BrowseFailure::is_connection_lost)
    {
        *session = None;
    }

    match result? {
        Answer::Listed(listing) => Ok(BrowseResponse::Listed {
            request: number,
            path: listing.path().to_owned(),
            entries: listing.entries().to_vec(),
        }),
        Answer::Changed(outcome) => Ok(BrowseResponse::Changed {
            request: number,
            outcome,
        }),
    }
}

/// Creates one directory, reporting a name that is already taken as exactly that.
///
/// The existence of the target is asked of the server before the create, because the
/// SFTP failure code for "already there" is the same generic failure as every other
/// refusal: without the check the user would read "Failure" and not know that the
/// name was the problem.
async fn create_directory(session: &SftpSession, directory: &str, name: &str) -> MutationOutcome {
    let path = join_path(directory, name);
    let action = MutationAction::CreateDirectory { path: path.clone() };
    let target_kind = Some(FileKind::Directory);
    match session.try_exists(&path).await {
        Ok(true) => {
            return MutationOutcome::refused(
                action,
                BrowseFailure::AlreadyExists { path: path.clone() },
            );
        }
        Ok(false) => {}
        Err(error) => return MutationOutcome::refused(action, describe(&error, &path)),
    }
    match session.create_dir(&path).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(path, target_kind)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &path)),
    }
}

/// Renames one entry inside its own directory.
///
/// The new name must be free: a rename onto an existing entry would silently replace
/// it, which is a deletion nobody asked for. The answer names the path that now
/// exists, so a report reads as the directory's new state.
async fn rename(session: &SftpSession, from: String, to: String) -> MutationOutcome {
    let action = MutationAction::Rename {
        from: from.clone(),
        to: to.clone(),
    };
    if let Err(error) = session.symlink_metadata(&from).await {
        return MutationOutcome::refused(action, describe(&error, &from));
    }
    match session.try_exists(&to).await {
        Ok(true) => {
            return MutationOutcome::refused(
                action,
                BrowseFailure::AlreadyExists { path: to.clone() },
            );
        }
        Ok(false) => {}
        Err(error) => return MutationOutcome::refused(action, describe(&error, &to)),
    }
    match session.rename(&from, &to).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(to, None)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &to)),
    }
}

/// Changes POSIX permissions on one remote entry via SFTP `setstat`.
async fn set_permissions(session: &SftpSession, path: String, mode: u32) -> MutationOutcome {
    let action = MutationAction::SetPermissions {
        path: path.clone(),
        mode,
    };
    if mode > 0o7777 {
        return MutationOutcome::refused(
            action,
            BrowseFailure::Refused {
                reason: format!("invalid permission mode: {mode:o}"),
            },
        );
    }
    let attrs = FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::empty()
    };
    match session.set_metadata(&path, attrs).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(path, None)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &path)),
    }
}

/// Deletes one entry, and everything inside it when it is a directory.
///
/// SFTP has no recursive delete, so the tree is walked first and then removed from
/// the leaves up: a directory is only removed once the paths below it are gone, which
/// is the only order the server accepts. Every step is reported, so a delete that
/// partly happened is visible as the partial result it is.
async fn delete(session: &SftpSession, path: String, kind: FileKind) -> MutationOutcome {
    let action = MutationAction::Delete {
        path: path.clone(),
        kind,
    };
    let (order, mut steps) = removal_order(session, path, kind).await;
    for (path, kind) in order.into_iter().rev() {
        if steps
            .iter()
            .any(|step| !step.is_done() && step.path() == path)
        {
            // The walk already reported this path: a second reason about the same path
            // would read as two different problems.
            continue;
        }
        if kind.is_directory() && has_failed_below(&steps, &path) {
            // Removing it now could only produce "directory not empty", which would
            // point at the wrong path: the real reason is already in the report.
            steps.push(MutationStep::failed(
                path,
                Some(kind),
                BrowseFailure::Refused {
                    reason: "an item inside this directory was not deleted, so the directory was left in place"
                        .to_owned(),
                },
            ));
            continue;
        }
        let outcome = if kind.is_directory() {
            session.remove_dir(&path).await
        } else {
            session.remove_file(&path).await
        };
        match outcome {
            Ok(()) => steps.push(MutationStep::done(path, Some(kind))),
            Err(error) => steps.push(MutationStep::failed(
                path.clone(),
                Some(kind),
                describe(&error, &path),
            )),
        }
    }
    MutationOutcome::new(action, steps)
}

/// Every path under one entry, parents before their contents.
///
/// The walk also reports what it could not read: a directory whose listing is
/// refused stops the walk at that directory instead of inventing its contents. What
/// it returns is the removal order reversed by the caller, and the failures it found
/// on the way.
async fn removal_order(
    session: &SftpSession,
    root: String,
    kind: FileKind,
) -> (Vec<(String, FileKind)>, Vec<MutationStep>) {
    let mut order: Vec<(String, FileKind)> = Vec::new();
    let mut steps: Vec<MutationStep> = Vec::new();
    let mut pending: Vec<(String, Option<FileKind>)> = vec![(root, Some(kind))];
    while let Some((path, known)) = pending.pop() {
        let kind = match known {
            Some(kind) => kind,
            None => match session.symlink_metadata(&path).await {
                Ok(metadata) => kind_of(&metadata),
                Err(error) => {
                    steps.push(MutationStep::failed(
                        path.clone(),
                        None,
                        describe(&error, &path),
                    ));
                    continue;
                }
            },
        };
        if !kind.is_directory() {
            order.push((path, kind));
            continue;
        }
        match session.read_dir(&path).await {
            Ok(children) => {
                order.push((path.clone(), kind));
                for child in children {
                    let name = child.file_name();
                    // "." and ".." are the walk's own navigation, not entries.
                    if !is_single_name(&name) {
                        continue;
                    }
                    pending.push((join_path(&path, &name), Some(kind_of(&child.metadata()))));
                }
            }
            Err(error) => steps.push(MutationStep::failed(
                path.clone(),
                Some(kind),
                describe(&error, &path),
            )),
        }
    }
    (order, steps)
}

/// Whether a path below this directory was already reported as unchanged.
fn has_failed_below(steps: &[MutationStep], directory: &str) -> bool {
    let prefix = format!("{directory}/");
    steps
        .iter()
        .any(|step| !step.is_done() && step.path().starts_with(&prefix))
}

/// What one metadata record says an entry is.
fn kind_of(metadata: &russh_sftp::client::fs::Metadata) -> FileKind {
    match metadata.file_type() {
        FileType::Dir => FileKind::Directory,
        FileType::File => FileKind::File,
        FileType::Symlink => FileKind::Symlink,
        FileType::Other => FileKind::Other,
    }
}

/// The SFTP session of this connection, opened on first use./// The SFTP session of this connection, opened on first use.
async fn open_session<'a>(
    slot: &'a mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
) -> Result<&'a mut SftpSession, BrowseFailure> {
    if slot.is_none() {
        let (reply, answer) = oneshot::channel();
        if commands.send(Command::Sftp(reply)).is_err() {
            return Err(BrowseFailure::ConnectionLost {
                reason: "the SSH connection is no longer open".to_owned(),
            });
        }
        let channel = answer
            .await
            .map_err(|_| BrowseFailure::ConnectionLost {
                reason: "the SSH connection ended before the channel was opened".to_owned(),
            })?
            .map_err(|failure| match failure {
                ChannelFailure::Unavailable { reason } => BrowseFailure::Unavailable { reason },
                ChannelFailure::Lost { reason } => BrowseFailure::ConnectionLost { reason },
            })?;
        let config = Config {
            request_timeout_secs: REQUEST_TIMEOUT_SECS,
            ..Config::default()
        };
        // A server without the subsystem accepts the channel request and then says
        // nothing, so the handshake that never answers is what "no SFTP here" looks
        // like from this side. The reason says which of the two happened.
        let opened = SftpSession::new_with_config(channel.into_stream(), config)
            .await
            .map_err(|error| BrowseFailure::Unavailable {
                reason: match error {
                    SftpError::Timeout => "the server did not answer the sftp handshake".to_owned(),
                    other => other.to_string(),
                },
            })?;
        *slot = Some(opened);
    }
    slot.as_mut().ok_or(BrowseFailure::Unavailable {
        reason: "the sftp session could not be opened".to_owned(),
    })
}

/// Resolves one path on the server.
async fn canonicalize(session: &SftpSession, path: &str) -> Result<String, BrowseFailure> {
    session
        .canonicalize(path)
        .await
        .map_err(|error| describe(&error, path))
}

/// Reads one directory, classifying what the server did.
async fn read_directory(
    session: &mut SftpSession,
    path: String,
) -> Result<DirectoryListing, BrowseFailure> {
    let mut entries: Vec<DirEntry> = match session.read_dir(&path).await {
        Ok(read_dir) => read_dir
            .filter_map(|entry| {
                let name = entry.file_name();
                let metadata = entry.metadata();
                let kind = kind_of(&metadata);
                let size = match kind {
                    FileKind::Directory => None,
                    _ => metadata.size,
                };
                DirEntry::new(name, kind, size).map(|entry| {
                    entry
                        .with_modified(metadata.mtime.map(u64::from))
                        .with_permissions(metadata.permissions)
                })
            })
            .collect(),
        Err(error) => {
            // A path that exists but is a file is answered by OpenSSH with either a
            // plain failure or "no such file", because a file cannot be opened as a
            // directory. The entry is therefore looked at before the failure is
            // reported: "not a directory" is what the user did, and it says more than
            // the code the server chose.
            let failure = describe(&error, &path);
            if matches!(
                failure,
                BrowseFailure::Refused { .. } | BrowseFailure::NotFound { .. }
            ) && let Ok(metadata) = session.metadata(&path).await
                && !metadata.is_dir()
            {
                return Err(BrowseFailure::NotADirectory { path: path.clone() });
            }
            return Err(failure);
        }
    };
    for entry in &mut entries {
        if entry.kind() == FileKind::Symlink {
            let full = join_path(&path, entry.name());
            if let Ok(target) = session.read_link(&full).await {
                *entry = entry.clone().with_link_target(Some(target));
            }
        }
    }
    Ok(DirectoryListing::new(path, entries))
}

/// The failure one SFTP error describes, named for the path it happened at.
fn describe(error: &SftpError, path: &str) -> BrowseFailure {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => BrowseFailure::NotFound {
                path: path.to_owned(),
            },
            StatusCode::PermissionDenied => BrowseFailure::PermissionDenied {
                path: path.to_owned(),
            },
            StatusCode::NoConnection | StatusCode::ConnectionLost => {
                BrowseFailure::ConnectionLost {
                    reason: status.error_message.clone(),
                }
            }
            other => BrowseFailure::Refused {
                reason: format!("{} ({other})", status.error_message),
            },
        },
        SftpError::Timeout => BrowseFailure::ConnectionLost {
            reason: "the server did not answer the SFTP request".to_owned(),
        },
        SftpError::IO(reason) | SftpError::Limited(reason) => BrowseFailure::ConnectionLost {
            reason: reason.clone(),
        },
        other => BrowseFailure::Refused {
            reason: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_path_is_reported_as_the_path_the_user_asked_for() {
        let status = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::NoSuchFile,
            error_message: "No such file".to_owned(),
            language_tag: String::new(),
        };
        let failure = describe(&SftpError::Status(status), "/home/deploy/文档");
        assert_eq!(
            failure,
            BrowseFailure::NotFound {
                path: "/home/deploy/文档".to_owned()
            }
        );
        assert!(failure.to_string().contains("/home/deploy/文档"));
    }

    #[test]
    fn a_refused_directory_is_not_a_lost_connection() {
        let status = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::PermissionDenied,
            error_message: "Permission denied".to_owned(),
            language_tag: String::new(),
        };
        let failure = describe(&SftpError::Status(status), "/root");
        assert!(!failure.is_connection_lost());
        assert_eq!(
            failure.path(),
            Some("/root"),
            "the failure names the directory"
        );
    }

    #[test]
    fn a_broken_transport_is_a_lost_connection() {
        let failure = describe(&SftpError::IO("channel closed".to_owned()), "/home");
        assert!(failure.is_connection_lost());
        assert!(!failure.to_string().is_empty());
    }

    #[test]
    fn a_directory_is_left_in_place_when_something_inside_it_was_refused() {
        let steps = vec![
            MutationStep::done("/home/deploy/tree/a.txt", Some(FileKind::File)),
            MutationStep::failed(
                "/home/deploy/tree/sub/locked.txt",
                Some(FileKind::File),
                BrowseFailure::PermissionDenied {
                    path: "/home/deploy/tree/sub/locked.txt".to_owned(),
                },
            ),
        ];
        assert!(
            has_failed_below(&steps, "/home/deploy/tree"),
            "a refused item below stops the directory from being removed"
        );
        assert!(has_failed_below(&steps, "/home/deploy/tree/sub"));
        assert!(
            !has_failed_below(&steps, "/home/deploy/tree/sub/locked.txt"),
            "an item is not below itself"
        );
        assert!(
            !has_failed_below(&steps, "/home/deploy/tre"),
            "a prefix of a name is not a parent directory"
        );
        assert!(
            !has_failed_below(&steps[..1], "/home/deploy/tree"),
            "items that were removed do not stop anything"
        );
    }

    #[test]
    fn a_link_stops_accepting_requests_once_it_is_closed() {
        let (requests, _request_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_responses_tx, responses) = tokio::sync::mpsc::unbounded_channel();
        let mut link = FileLink::new(requests, responses);
        assert!(link.send(BrowseRequest::Home { request: 1 }));
        link.close();
        assert!(link.is_closed());
        assert!(
            !link.send(BrowseRequest::Home { request: 2 }),
            "a closed link must not promise an answer"
        );
        assert!(link.drain().is_empty());
    }

    #[test]
    fn remote_file_changed_detects_size_and_mtime_differences() {
        let base = RemoteFileMeta {
            size: 128,
            modified_unix: Some(1_700_000_000),
            permissions: Some(0o644),
        };
        assert!(!remote_file_changed(&base, &base));
        assert!(remote_file_changed(
            &base,
            &RemoteFileMeta {
                size: 129,
                ..base.clone()
            }
        ));
        assert!(remote_file_changed(
            &base,
            &RemoteFileMeta {
                modified_unix: Some(1_700_000_001),
                ..base.clone()
            }
        ));
        assert!(!remote_file_changed(
            &base,
            &RemoteFileMeta {
                permissions: Some(0o600),
                ..base.clone()
            }
        ));
    }

    #[test]
    fn file_link_routes_file_ops_and_stops_when_closed() {
        let (mut link, mut wiring) = channel();
        let req = FileOpRequest::CreateEmptyFile {
            request: 7,
            directory: "/tmp".to_owned(),
            name: "new.txt".to_owned(),
        };
        assert!(link.send_op(req.clone()));
        assert_eq!(wiring.op_requests.try_recv().ok(), Some(req));
        wiring
            .op_responses
            .send(FileOpResponse::EmptyFileCreated {
                request: 7,
                path: "/tmp/new.txt".to_owned(),
            })
            .expect("send response");
        assert_eq!(
            link.drain_ops(),
            vec![FileOpResponse::EmptyFileCreated {
                request: 7,
                path: "/tmp/new.txt".to_owned(),
            }]
        );
        link.close();
        assert!(!link.send_op(FileOpRequest::CreateEmptyFile {
            request: 8,
            directory: "/tmp".to_owned(),
            name: "other.txt".to_owned(),
        }));
    }
}
