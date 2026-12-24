//! Uploading and downloading files over the connection the terminal authenticated (R10, R17).
//!
//! A transfer is its own task on its own SFTP channel, so a long upload never stops the
//! terminal from reading or writing, and a second transfer runs beside the first. Four
//! rules decide what this module may report:
//!
//! * nothing is written into an existing target before the user answers
//!   [`TransferUpdate::TargetExists`]. Until that answer the task is held, so a session
//!   that closes or a transfer that is cancelled leaves the original file exactly as it
//!   was;
//! * the bytes go into a recognizable temporary file (`.shellune-part-*`) next to the
//!   target. Only after that file is closed and its size checked is it renamed onto the
//!   target, which is why [`TransferUpdate::Completed`] means "the target holds the
//!   content" and never "the temporary file was written";
//! * a cancellation or failure removes the temporary file when the bytes already
//!   written cannot be checked again. A prefix that was flushed and recorded is kept,
//!   with its checkpoint, so a later attempt can resume it. A partial file nobody
//!   mentions is still worse than one that is named. The other case that keeps a file
//!   is a replacement that failed after the old target was already gone: there the
//!   completed copy is the only one left, so it is kept and named;
//! * every event carries the task's [`TransferId`], so a message from an attempt that
//!   already ended cannot make a newer task look finished. A new attempt resumes only
//!   when its request carries a checkpoint and the source and partial file still match
//!   it. Otherwise it reports that refusal and writes nothing, and a restart with no
//!   checkpoint begins at the first byte.

use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, RawSftpSession, SftpSession};
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, Packet, StatusCode};
use sha2::{Digest, Sha256};
use shellune_core::{
    OverwriteChoice, PartialRecord, ResumeHint, ResumeRefusal, Transfer, TransferDirection,
    TransferEvent, TransferFailure, TransferId, TransferProtocol, TransferUpdate, is_single_name,
    join_path, parent_path,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::scp;
use crate::session::Command;
use crate::sftp::{ChannelFailure, REQUEST_TIMEOUT_SECS};

/// The prefix of the file a transfer writes before the target's own name exists.
///
/// It is recognizable on purpose: a leftover of this shape names itself as a partial
/// transfer, in a directory listing, without any other tool having to explain it. The
/// value and the rule that builds the path live in shellune-core, so the window can name
/// the same file after a connection that ended.
pub const PARTIAL_PREFIX: &str = shellune_core::PARTIAL_PREFIX;

/// How many bytes are moved between two checks of the cancel channel.
///
/// Small enough that a cancel is noticed within one chunk, large enough that a transfer
/// of a few megabytes is not a million round trips.
const CHUNK: usize = 64 * 1024;

/// Maximum size of each bounded anchor window (leading and trailing) checked during
/// fast resume when the server does not advertise a server-side hash extension.
const ANCHOR_LEN: u64 = 64 * 1024;

/// Maximum read size per `SSH_FXP_READ` packet used when reading bounded anchors over
/// `RawSftpSession` (universally safe across SFTP v3 servers without `limits`).
const ANCHOR_READ_CHUNK: u32 = 32 * 1024;

/// OpenSSH atomic rename extension (`posix-rename@openssh.com` v1).
const EXT_POSIX_RENAME: &str = "posix-rename@openssh.com";

/// SFTP server-side file hashing extension names (`draft-ietf-secsh-filexfer-extensions`).
const EXT_CHECK_FILE: &str = "check-file";
const EXT_CHECK_FILE_NAME: &str = "check-file-name";

/// Maximum number of per-entry errors included verbatim in a directory transfer failure
/// summary before reporting the remaining error count.
const MAX_DIR_ERROR_ITEMS: usize = 6;

/// How often progress is reported at most.
///
/// The view needs a number that moves, not one update per chunk: an unbounded stream of
/// reports would spend the window's time drawing bytes nobody can read.
pub(crate) const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// One transfer the application asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferRequest {
    /// The task's identifier, carried by every event it produces.
    pub transfer: TransferId,
    /// Which way the bytes move.
    pub direction: TransferDirection,
    /// Local file for an upload, remote path for a download.
    pub source: String,
    /// Remote path for an upload, local file for a download.
    pub destination: String,
    /// A checkpoint to re-check before continuing. `None` starts at the first byte.
    pub resume: Option<ResumeHint>,
    /// Which protocol moves the bytes: the one the user chose for the host, or for this
    /// one task. A failure of that protocol is reported as that protocol's failure and
    /// is never retried over the other one.
    pub protocol: TransferProtocol,
    /// Whether a directory source is copied with its contents, which is only ever true
    /// because the user asked for it.
    pub recursive: bool,
}

impl TransferRequest {
    /// The request that performs one queued transfer.
    #[must_use]
    pub fn for_transfer(transfer: &Transfer) -> Self {
        Self {
            transfer: transfer.id(),
            direction: transfer.direction(),
            source: transfer.source().to_owned(),
            destination: transfer.destination().to_owned(),
            resume: transfer.resume_hint().cloned(),
            protocol: transfer.protocol(),
            recursive: transfer.is_recursive(),
        }
    }
}

/// What the window tells a transfer task to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferCommand {
    /// Start the task described by the request.
    Start(TransferRequest),
    /// Answer the question about an existing target.
    Decide {
        /// The task the answer belongs to.
        transfer: TransferId,
        /// What the user chose.
        choice: OverwriteChoice,
    },
    /// Pause an active SFTP file transfer, flushing a durable [`ResumeHint`] checkpoint.
    Pause {
        /// The task to pause.
        transfer: TransferId,
    },
    /// Resume a paused SFTP file transfer from its verified [`ResumeHint`] checkpoint.
    Resume {
        /// The task to resume.
        transfer: TransferId,
    },
    /// Stop the task, leaving the target untouched.
    Cancel {
        /// The task to stop.
        transfer: TransferId,
    },
}

/// One message from the window to a running task.
enum TaskMessage {
    Decide(OverwriteChoice),
    Pause,
    Resume,
    Cancel,
}

/// Signal observed between copied chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interrupt {
    None,
    Pause,
    Cancel,
}

/// The connection thread's side of the transfer tasks.
pub(crate) struct Wiring {
    /// Commands the window sent.
    pub commands: UnboundedReceiver<TransferCommand>,
    /// Where the tasks report to.
    pub events: UnboundedSender<TransferEvent>,
}

/// The application's side of one connection's transfers.
///
/// It works like [`crate::FileLink`]: a closed link answers false instead of queueing a
/// command nobody will serve, so the window can report a connection that is gone rather
/// than wait for an answer that will never come.
pub struct TransferLink {
    commands: UnboundedSender<TransferCommand>,
    events: UnboundedReceiver<TransferEvent>,
    closed: bool,
    /// The worker's event sender is gone, so nothing further will arrive.
    events_closed: bool,
}

impl TransferLink {
    /// A link over the two channels the session created for it.
    pub(crate) fn new(
        commands: UnboundedSender<TransferCommand>,
        events: UnboundedReceiver<TransferEvent>,
    ) -> Self {
        Self {
            commands,
            events,
            closed: false,
            events_closed: false,
        }
    }

    /// Asks for something, returning whether the request reached the connection.
    pub fn send(&mut self, command: TransferCommand) -> bool {
        if self.closed {
            return false;
        }
        if self.commands.send(command).is_err() {
            self.closed = true;
            return false;
        }
        true
    }

    /// Every event that arrived since the last call.
    ///
    /// An event that was sent before the worker disappeared is still returned. The
    /// link then reports [`Self::events_open`] as false, so the window can stop waiting
    /// without dropping an event that was already queued.
    pub fn drain(&mut self) -> Vec<TransferEvent> {
        let mut events = Vec::new();
        loop {
            match self.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.events_closed = true;
                    break;
                }
            }
        }
        events
    }

    /// Whether the worker can still report a later settlement.
    #[must_use]
    pub fn events_open(&self) -> bool {
        !self.events_closed
    }

    /// Stops sending; used when the session is closed.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the link stopped accepting commands.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

/// Serves transfer commands until the connection ends.
///
/// Each task runs on its own, so one slow file neither blocks the next transfer nor the
/// terminal. The map only exists to route a decision or a cancellation to the task that
/// asked for it.
pub(crate) async fn serve(wiring: Wiring, commands: UnboundedSender<Command>) {
    let Wiring {
        commands: mut incoming,
        events,
    } = wiring;
    let mut tasks: HashMap<TransferId, UnboundedSender<TaskMessage>> = HashMap::new();
    while let Some(command) = incoming.recv().await {
        match command {
            TransferCommand::Start(request) => {
                let id = request.transfer;
                let (messages, receiver) = unbounded_channel();
                tasks.insert(id, messages);
                tokio::spawn(run(request, commands.clone(), events.clone(), receiver));
            }
            TransferCommand::Decide { transfer, choice } => {
                if let Some(sender) = tasks.get(&transfer) {
                    let _ = sender.send(TaskMessage::Decide(choice));
                }
            }
            TransferCommand::Pause { transfer } => {
                if let Some(sender) = tasks.get(&transfer) {
                    let _ = sender.send(TaskMessage::Pause);
                }
            }
            TransferCommand::Resume { transfer } => {
                if let Some(sender) = tasks.get(&transfer) {
                    let _ = sender.send(TaskMessage::Resume);
                }
            }
            TransferCommand::Cancel { transfer } => {
                if let Some(sender) = tasks.get(&transfer) {
                    let _ = sender.send(TaskMessage::Cancel);
                }
            }
        }
        // A task whose receiver is gone cannot be told anything any more.
        tasks.retain(|_, sender| !sender.is_closed());
    }
}

/// What one task ended with.
pub(crate) enum End {
    /// The target holds the transferred content.
    Completed(u64),
    /// The transfer stopped. The path is a partial file that stayed, and the hint is
    /// present only when that file was kept because its prefix can be checked again.
    Failed(TransferFailure, Option<String>, Option<ResumeHint>),
    /// The user stopped it. The hint is present only for a prefix that was kept.
    Cancelled(Option<String>, Option<ResumeHint>),
}

/// The user's answer about an existing target.
enum Decision {
    Replace,
    Keep,
    Cancel,
}

/// What an existing target produced.
pub(crate) enum Question {
    /// The target may be replaced.
    Replace,
    /// The transfer must not write the target.
    Stop(End),
}

/// One running task and the ways it can be interrupted.
pub(crate) struct Job {
    id: TransferId,
    events: UnboundedSender<TransferEvent>,
    messages: UnboundedReceiver<TaskMessage>,
}

impl Job {
    pub(crate) fn report(&self, update: TransferUpdate) {
        let _ = self.events.send(TransferEvent {
            transfer: self.id,
            update,
        });
    }

    pub(crate) fn progress(&self, transferred: u64, total: Option<u64>) {
        self.report(TransferUpdate::Progress { transferred, total });
    }

    fn checkpoint(&self, hint: ResumeHint) {
        self.report(TransferUpdate::Checkpoint(hint));
    }

    /// Waits for the answer about an existing target.
    ///
    /// A cancel, and a channel that is gone because the session ended, mean the same
    /// thing here: nothing was written, so nothing is replaced.
    async fn decide(&mut self) -> Decision {
        loop {
            match self.messages.recv().await {
                Some(TaskMessage::Decide(choice)) => {
                    return if choice.replaces() {
                        Decision::Replace
                    } else {
                        Decision::Keep
                    };
                }
                Some(TaskMessage::Pause | TaskMessage::Resume) => {}
                Some(TaskMessage::Cancel) | None => return Decision::Cancel,
            }
        }
    }

    /// Polls for a pending cancel or pause command between copied chunks.
    fn poll_interrupt(&mut self) -> Interrupt {
        let mut paused = false;
        loop {
            match self.messages.try_recv() {
                Ok(TaskMessage::Cancel) | Err(TryRecvError::Disconnected) => {
                    return Interrupt::Cancel;
                }
                Ok(TaskMessage::Pause) => paused = true,
                Ok(TaskMessage::Resume) => paused = false,
                // A decision that arrives after the question was answered is not a
                // cancellation: the transfer is already running.
                Ok(TaskMessage::Decide(_)) => {}
                Err(TryRecvError::Empty) => {
                    return if paused {
                        Interrupt::Pause
                    } else {
                        Interrupt::None
                    };
                }
            }
        }
    }

    /// Blocks while paused until either [`TransferCommand::Resume`] (`true`) or
    /// [`TransferCommand::Cancel`] / channel close (`false`) arrives.
    async fn wait_while_paused(&mut self) -> bool {
        loop {
            match self.messages.recv().await {
                Some(TaskMessage::Resume) => return true,
                Some(TaskMessage::Cancel) | None => return false,
                Some(TaskMessage::Pause | TaskMessage::Decide(_)) => {}
            }
        }
    }

    /// Whether a cancel arrived while bytes were moving.
    ///
    /// It is asked between chunks rather than by racing the write, so a chunk that is
    /// already in flight is never abandoned half-sent.
    pub(crate) fn interrupted(&mut self) -> bool {
        matches!(self.poll_interrupt(), Interrupt::Cancel)
    }
}

/// Runs one transfer to its end and reports it.
///
/// Which protocol moves the bytes is the request's own decision. A failure of that
/// protocol is reported as it is: nothing here tries the other one behind the user's
/// back, because "the copy failed" and "the copy silently used another protocol" are
/// different outcomes and only the first one is honest.
async fn run(
    request: TransferRequest,
    commands: UnboundedSender<Command>,
    events: UnboundedSender<TransferEvent>,
    messages: UnboundedReceiver<TaskMessage>,
) {
    let mut job = Job {
        id: request.transfer,
        events,
        messages,
    };
    let end = match request.protocol {
        TransferProtocol::Scp => scp_transfer(&commands, &request, &mut job).await,
        TransferProtocol::Sftp => sftp_transfer(&commands, &request, &mut job).await,
        // ZMODEM and trzsz travel inside the terminal stream and are run by the pane
        // that saw their handshake (R8); the SSH file channel never carries them.
        TransferProtocol::Zmodem | TransferProtocol::Trzsz => End::Failed(
            TransferFailure::Refused {
                reason: format!(
                    "{} runs inside the terminal, not over the SSH file channel",
                    request.protocol
                ),
            },
            None,
            None,
        ),
    };
    match end {
        End::Completed(bytes) => job.report(TransferUpdate::Completed { bytes }),
        End::Failed(failure, residue, resume) => {
            job.report(TransferUpdate::Failed {
                failure,
                residue,
                resume,
            });
        }
        End::Cancelled(residue, resume) => {
            job.report(TransferUpdate::Cancelled { residue, resume });
        }
    }
}

/// Copies one entry with the traditional SCP protocol (R10).
///
/// SCP has no resume and no directory management: a checkpoint that reached this path is
/// refused before anything is written, and the only directory it touches is the tree the
/// user explicitly asked to copy.
async fn scp_transfer(
    commands: &UnboundedSender<Command>,
    request: &TransferRequest,
    job: &mut Job,
) -> End {
    if let Some(failure) = scp::refuse_resume(request) {
        return End::Failed(failure, None, None);
    }
    match request.direction {
        TransferDirection::Upload => scp::upload(commands, request, job).await,
        TransferDirection::Download => scp::download(commands, request, job).await,
    }
}

/// Copies one entry (file or recursive directory) over the SFTP subsystem, which is also
/// the only protocol that browses and resumes.
async fn sftp_transfer(
    commands: &UnboundedSender<Command>,
    request: &TransferRequest,
    job: &mut Job,
) -> End {
    let mut sftp = match TransferSftp::open(commands).await {
        Ok(sftp) => sftp,
        Err(failure) => return End::Failed(failure, None, None),
    };
    let end = match request.direction {
        TransferDirection::Upload => upload(&mut sftp, request, job).await,
        TransferDirection::Download => download(&mut sftp, request, job).await,
    };
    sftp.close().await;
    end
}

/// Opens a raw SSH channel for the SFTP subsystem.
async fn open_sftp_channel(
    commands: &UnboundedSender<Command>,
) -> Result<russh::Channel<russh::client::Msg>, TransferFailure> {
    let (reply, answer) = oneshot::channel();
    if commands.send(Command::Sftp(reply)).is_err() {
        return Err(TransferFailure::ConnectionLost);
    }
    match answer.await {
        Ok(Ok(channel)) => Ok(channel),
        Ok(Err(ChannelFailure::Unavailable { reason })) => Err(TransferFailure::Refused { reason }),
        Ok(Err(ChannelFailure::Lost { .. })) | Err(_) => Err(TransferFailure::ConnectionLost),
    }
}

/// Bounded anchor digests read from a remote or local file.
struct AnchorProbe {
    head_sha256: String,
    tail_sha256: String,
    head_bytes: Vec<u8>,
    tail_bytes: Vec<u8>,
    #[cfg_attr(not(test), allow(dead_code))]
    bytes_read: u64,
}

/// Lightweight SFTP extension wrapper over `RawSftpSession` that preserves the full
/// `SSH_FXP_VERSION` extension map (`posix-rename@openssh.com`, `check-file` /
/// `check-file-name`) and provides non-prefetching bounded range reads.
struct SftpExtensions {
    raw: RawSftpSession,
    posix_rename: bool,
    check_file_sha256: bool,
}

impl SftpExtensions {
    async fn new<S>(stream: S, timeout_secs: u64) -> Result<Self, SftpError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let config = Config {
            request_timeout_secs: timeout_secs,
            ..Config::default()
        };
        let raw = RawSftpSession::new_with_config(stream, config);
        let version = raw.init().await?;
        let posix_rename = version
            .extensions
            .get(EXT_POSIX_RENAME)
            .is_some_and(|ver| ver == "1");
        let check_file_sha256 = supports_sha256_extension(&version.extensions);
        Ok(Self {
            raw,
            posix_rename,
            check_file_sha256,
        })
    }

    fn supports_posix_rename(&self) -> bool {
        self.posix_rename
    }

    fn supports_check_file_sha256(&self) -> bool {
        self.check_file_sha256
    }

    /// Atomically replaces `newpath` with `oldpath` via `posix-rename@openssh.com`.
    async fn posix_rename(&self, oldpath: &str, newpath: &str) -> Result<(), SftpError> {
        let mut data = Vec::with_capacity(oldpath.len() + newpath.len() + 8);
        encode_sftp_string(&mut data, oldpath);
        encode_sftp_string(&mut data, newpath);
        match self.raw.extended(EXT_POSIX_RENAME, data).await? {
            Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
            Packet::Status(status) => Err(SftpError::Status(status)),
            _ => Err(SftpError::UnexpectedPacket),
        }
    }

    /// Requests a server-side SHA-256 digest of `path[start..start + length]` via
    /// `check-file-name`, returning `Ok(None)` if unsupported or unparseable.
    async fn check_file_sha256(
        &self,
        path: &str,
        start: u64,
        length: u64,
    ) -> Result<Option<String>, SftpError> {
        if !self.check_file_sha256 {
            return Ok(None);
        }
        let mut data = Vec::with_capacity(path.len() + 36);
        encode_sftp_string(&mut data, path);
        encode_sftp_string(&mut data, "sha256");
        data.extend_from_slice(&start.to_be_bytes());
        data.extend_from_slice(&length.to_be_bytes());
        // block-size = 0 requests a single hash over the entire range.
        data.extend_from_slice(&0u32.to_be_bytes());
        match self.raw.extended(EXT_CHECK_FILE_NAME, data).await? {
            Packet::ExtendedReply(reply) => Ok(parse_check_file_sha256_reply(&reply.data)),
            Packet::Status(status) if status.status_code == StatusCode::OpUnsupported => Ok(None),
            Packet::Status(status) => Err(SftpError::Status(status)),
            _ => Ok(None),
        }
    }

    /// Reads the bounded leading (`0..min(64 KiB, offset)`) and trailing
    /// (`offset - min(64 KiB, offset)..offset`) anchor windows without speculative prefetch.
    async fn read_anchors(
        &self,
        path: &str,
        confirmed_offset: u64,
    ) -> Result<AnchorProbe, SftpError> {
        let handle = self
            .raw
            .open(path, OpenFlags::READ, FileAttributes::empty())
            .await?
            .handle;
        let result = self.read_anchors_handle(&handle, confirmed_offset).await;
        let _ = self.raw.close(handle).await;
        result
    }

    async fn read_anchors_handle(
        &self,
        handle: &str,
        confirmed_offset: u64,
    ) -> Result<AnchorProbe, SftpError> {
        let head_len = confirmed_offset.min(ANCHOR_LEN);
        let head_bytes = self.read_exact_at(handle, 0, head_len).await?;
        let mut bytes_read = head_bytes.len() as u64;

        let tail_bytes = if confirmed_offset <= ANCHOR_LEN {
            head_bytes.clone()
        } else if confirmed_offset < ANCHOR_LEN * 2 {
            let extra_len = confirmed_offset - ANCHOR_LEN;
            let extra = self.read_exact_at(handle, ANCHOR_LEN, extra_len).await?;
            bytes_read += extra.len() as u64;
            let keep_from = (confirmed_offset - ANCHOR_LEN) as usize;
            let mut tail = Vec::with_capacity(ANCHOR_LEN as usize);
            tail.extend_from_slice(&head_bytes[keep_from..]);
            tail.extend_from_slice(&extra);
            tail
        } else {
            let tail_start = confirmed_offset - ANCHOR_LEN;
            let tail = self.read_exact_at(handle, tail_start, ANCHOR_LEN).await?;
            bytes_read += tail.len() as u64;
            tail
        };

        Ok(AnchorProbe {
            head_sha256: sha256_hex(&head_bytes),
            tail_sha256: sha256_hex(&tail_bytes),
            head_bytes,
            tail_bytes,
            bytes_read,
        })
    }

    async fn read_exact_at(
        &self,
        handle: &str,
        start: u64,
        len: u64,
    ) -> Result<Vec<u8>, SftpError> {
        let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        let mut cursor = start;
        let mut remaining = len;
        while remaining > 0 {
            let want = u32::try_from(remaining.min(u64::from(ANCHOR_READ_CHUNK)))
                .unwrap_or(ANCHOR_READ_CHUNK);
            let data = self.raw.read(handle, cursor, want).await?.data;
            if data.is_empty() {
                return Err(SftpError::Status(russh_sftp::protocol::Status {
                    id: 0,
                    status_code: StatusCode::Eof,
                    error_message: "unexpected EOF while reading anchor".to_owned(),
                    language_tag: String::new(),
                }));
            }
            let got = data.len() as u64;
            if got > remaining {
                out.extend_from_slice(&data[..remaining as usize]);
                break;
            }
            out.extend_from_slice(&data);
            cursor += got;
            remaining -= got;
        }
        Ok(out)
    }

    fn close(self) {
        let _ = self.raw.close_session();
    }
}

fn supports_sha256_extension(extensions: &HashMap<String, String>) -> bool {
    for key in [EXT_CHECK_FILE, EXT_CHECK_FILE_NAME] {
        if let Some(value) = extensions.get(key) {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed
                    .split(',')
                    .any(|alg| alg.trim().eq_ignore_ascii_case("sha256"))
            {
                return true;
            }
        }
    }
    false
}

fn encode_sftp_string(buf: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(&bytes[..len as usize]);
}

fn parse_check_file_sha256_reply(data: &[u8]) -> Option<String> {
    if data.len() < 4 {
        return None;
    }
    let alg_len = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let rest = data.get(4..)?;
    let alg_bytes = rest.get(..alg_len)?;
    let alg = std::str::from_utf8(alg_bytes).ok()?;
    if !alg.eq_ignore_ascii_case("sha256") {
        return None;
    }
    let digest = rest.get(alg_len..)?;
    if digest.len() != 32 {
        return None;
    }
    Some(hex_encode(digest))
}

/// An SFTP transfer context pairing `SftpSession` (pipelined I/O) with a lazily opened
/// `SftpExtensions` handle reused across the whole transfer (including directory trees).
struct TransferSftp {
    session: SftpSession,
    commands: UnboundedSender<Command>,
    extensions: Option<SftpExtensions>,
    extensions_probed: bool,
}

impl TransferSftp {
    async fn open(commands: &UnboundedSender<Command>) -> Result<Self, TransferFailure> {
        let channel = open_sftp_channel(commands).await?;
        let config = Config {
            request_timeout_secs: REQUEST_TIMEOUT_SECS,
            ..Config::default()
        };
        let session = SftpSession::new_with_config(channel.into_stream(), config)
            .await
            .map_err(|error| match error {
                SftpError::Timeout => TransferFailure::ConnectionLost,
                other => TransferFailure::Refused {
                    reason: other.to_string(),
                },
            })?;
        Ok(Self {
            session,
            commands: commands.clone(),
            extensions: None,
            extensions_probed: false,
        })
    }

    fn session(&self) -> &SftpSession {
        &self.session
    }

    /// Lazily probes and caches `SftpExtensions` once per transfer task.
    async fn extensions(&mut self) -> Option<&SftpExtensions> {
        if !self.extensions_probed {
            self.extensions_probed = true;
            if let Ok(channel) = open_sftp_channel(&self.commands).await
                && let Ok(ext) =
                    SftpExtensions::new(channel.into_stream(), REQUEST_TIMEOUT_SECS).await
            {
                self.extensions = Some(ext);
            }
        }
        self.extensions.as_ref()
    }

    /// Commits `temporary` onto `target`. When `existing` is true, prefers atomic
    /// `posix-rename@openssh.com` and only falls back to remove+rename when unsupported.
    async fn replace_remote(
        &mut self,
        temporary: &str,
        target: &str,
        existing: bool,
    ) -> Result<(), SftpError> {
        if existing {
            if let Some(ext) = self.extensions().await
                && ext.supports_posix_rename()
            {
                match ext.posix_rename(temporary, target).await {
                    Ok(()) => return Ok(()),
                    Err(SftpError::Status(status))
                        if status.status_code == StatusCode::OpUnsupported => {}
                    Err(error) => return Err(error),
                }
            }
            self.session.remove_file(target).await?;
        }
        self.session.rename(temporary, target).await
    }

    async fn close(self) {
        if let Some(ext) = self.extensions {
            ext.close();
        }
        let _ = self.session.close().await;
    }
}

/// Source identity captured before this attempt writes.
struct SourceIdentity {
    size: u64,
    modified_unix: Option<u64>,
    /// SHA-256 of the whole source, only when no mtime could be recorded.
    content_sha256: Option<String>,
}

/// Incremental SHA-256 of the leading `0..min(64 KiB, offset)` anchor bytes.
struct HeadHasher {
    hasher: Sha256,
    absorbed: u64,
    fixed_digest: Option<String>,
}

impl HeadHasher {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            absorbed: 0,
            fixed_digest: None,
        }
    }

    fn from_resumed(confirmed_offset: u64, head_bytes: &[u8], expected_head: String) -> Self {
        if confirmed_offset >= ANCHOR_LEN {
            Self {
                hasher: Sha256::new(),
                absorbed: ANCHOR_LEN,
                fixed_digest: Some(expected_head),
            }
        } else {
            let mut hasher = Sha256::new();
            hasher.update(head_bytes);
            Self {
                hasher,
                absorbed: head_bytes.len() as u64,
                fixed_digest: None,
            }
        }
    }

    fn note(&mut self, bytes: &[u8]) {
        if self.absorbed >= ANCHOR_LEN {
            return;
        }
        let remaining = (ANCHOR_LEN - self.absorbed) as usize;
        let take = bytes.len().min(remaining);
        self.hasher.update(&bytes[..take]);
        self.absorbed += take as u64;
    }

    fn hash(&self) -> String {
        if let Some(fixed) = &self.fixed_digest {
            return fixed.clone();
        }
        hex_encode(&self.hasher.clone().finalize())
    }
}

/// Fixed-capacity ring buffer holding the trailing `min(offset, 64 KiB)` bytes.
struct TailWindow {
    buf: Vec<u8>,
    pos: usize,
    filled: usize,
}

impl TailWindow {
    fn new() -> Self {
        Self {
            buf: vec![0u8; ANCHOR_LEN as usize],
            pos: 0,
            filled: 0,
        }
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let mut window = Self::new();
        window.note(bytes);
        window
    }

    fn note(&mut self, bytes: &[u8]) {
        let cap = self.buf.len();
        if bytes.is_empty() || cap == 0 {
            return;
        }
        if bytes.len() >= cap {
            let start = bytes.len() - cap;
            self.buf.copy_from_slice(&bytes[start..]);
            self.pos = 0;
            self.filled = cap;
            return;
        }
        let first = (cap - self.pos).min(bytes.len());
        self.buf[self.pos..self.pos + first].copy_from_slice(&bytes[..first]);
        let second = bytes.len() - first;
        if second > 0 {
            self.buf[..second].copy_from_slice(&bytes[first..]);
        }
        self.pos = (self.pos + bytes.len()) % cap;
        self.filled = (self.filled + bytes.len()).min(cap);
    }

    fn hash(&self) -> String {
        let mut hasher = Sha256::new();
        if self.filled < self.buf.len() {
            hasher.update(&self.buf[..self.filled]);
        } else {
            hasher.update(&self.buf[self.pos..]);
            hasher.update(&self.buf[..self.pos]);
        }
        hex_encode(&hasher.finalize())
    }
}

/// Bytes confirmed for one partial file, and the checkpoint that names them.
struct Ledger {
    original: TransferId,
    direction: TransferDirection,
    source: String,
    destination: String,
    identity: SourceIdentity,
    generation: u64,
    offset: u64,
    hasher: Option<Sha256>,
    head: HeadHasher,
    tail: TailWindow,
    confirmed: Option<PartialRecord>,
    partial: String,
    record_path: PathBuf,
}

impl Ledger {
    fn fresh(
        id: TransferId,
        request: &TransferRequest,
        identity: SourceIdentity,
        partial: String,
    ) -> Self {
        Self {
            original: id,
            direction: request.direction,
            source: request.source.clone(),
            destination: request.destination.clone(),
            identity,
            generation: 1,
            offset: 0,
            hasher: Some(Sha256::new()),
            head: HeadHasher::new(),
            tail: TailWindow::new(),
            confirmed: None,
            partial,
            record_path: resume_record_path(id),
        }
    }

    fn note(&mut self, bytes: &[u8]) {
        if let Some(hasher) = &mut self.hasher {
            hasher.update(bytes);
        }
        self.head.note(bytes);
        self.tail.note(bytes);
        self.offset += bytes.len() as u64;
    }

    fn prefix_hash(&self) -> String {
        self.hasher
            .as_ref()
            .map(|hasher| hex_encode(&hasher.clone().finalize()))
            .unwrap_or_default()
    }

    fn record(&self) -> PartialRecord {
        PartialRecord {
            transfer: self.original,
            direction: self.direction,
            source: self.source.clone(),
            destination: self.destination.clone(),
            source_size: self.identity.size,
            source_modified_unix: self.identity.modified_unix,
            content_sha256: self.identity.content_sha256.clone(),
            prefix_sha256: self.prefix_hash(),
            head_sha256: (self.offset > 0).then(|| self.head.hash()),
            tail_sha256: (self.offset > 0).then(|| self.tail.hash()),
            confirmed_offset: self.offset,
            generation: self.generation,
        }
    }

    /// Snapshots the current offset and hashes as durably confirmed after a flush.
    fn mark_confirmed(&mut self) {
        if self.offset > 0 {
            self.confirmed = Some(self.record());
        }
    }

    fn confirmed_offset(&self) -> u64 {
        self.confirmed
            .as_ref()
            .map_or(0, |record| record.confirmed_offset)
    }

    fn hint_for(partial: &str, record_path: &Path, record: &PartialRecord) -> ResumeHint {
        ResumeHint {
            partial: partial.to_owned(),
            record: record_path.display().to_string(),
            offset: record.confirmed_offset,
            generation: record.generation,
        }
    }

    async fn persist_confirmed(&self) -> Option<ResumeHint> {
        let record = self.confirmed.as_ref()?;
        if record.confirmed_offset == 0 {
            return None;
        }
        if write_record(&self.record_path, record).await {
            Some(Self::hint_for(&self.partial, &self.record_path, record))
        } else {
            None
        }
    }

    async fn publish_confirmed(&self, job: &Job) {
        if let Some(hint) = self.persist_confirmed().await {
            job.checkpoint(hint);
        }
    }
}

/// A resume that already re-checked the source and the partial file.
struct Prepared<S, D> {
    source: S,
    destination: D,
    ledger: Ledger,
    written: u64,
}

/// Writes one local file or directory into the remote directory over SFTP.
async fn upload(sftp: &mut TransferSftp, request: &TransferRequest, job: &mut Job) -> End {
    let local = PathBuf::from(&request.source);
    let metadata = match tokio::fs::metadata(&local).await {
        Ok(metadata) => metadata,
        Err(_) => return End::Failed(TransferFailure::SourceUnreadable, None, None),
    };
    if metadata.is_dir() {
        if !request.recursive {
            return End::Failed(
                TransferFailure::Refused {
                    reason: "the source is a directory; choose recursive copy to transfer it"
                        .to_owned(),
                },
                None,
                None,
            );
        }
        if request.resume.is_some() {
            return End::Failed(
                TransferFailure::ResumeRefused {
                    reason: ResumeRefusal::Unsupported,
                },
                None,
                None,
            );
        }
        return upload_directory(sftp, &local, request, job).await;
    }
    upload_file(sftp, &local, request, job).await
}

/// Writes one local file into the remote directory, under a temporary name first.
async fn upload_file(
    sftp: &mut TransferSftp,
    local: &Path,
    request: &TransferRequest,
    job: &mut Job,
) -> End {
    let identity = match local_identity(local).await {
        Some(identity) => identity,
        None => return End::Failed(TransferFailure::SourceUnreadable, None, None),
    };
    let total = Some(identity.size);
    // A resume is refused before the overwrite question and before any write. The
    // refusal carries no progress, so the old offset cannot be mistaken for this attempt.
    let prepared = match prepare_upload(sftp, local, &identity, request).await {
        Ok(prepared) => prepared,
        Err(end) => return end,
    };
    let target = request.destination.clone();
    let target_directory = parent_path(&target).unwrap_or_else(|| "/".to_owned());
    let existing = sftp.session().symlink_metadata(&target).await.is_ok();
    match ask_about_target(existing, total, job).await {
        Question::Replace => {}
        // The question itself wrote nothing. A resumed partial belongs to the earlier
        // task, so this attempt must not delete it on the way out.
        Question::Stop(end) => return end,
    }
    if request.resume.is_some()
        && local_identity(local)
            .await
            .is_none_or(|again| !identity_matches(&identity, &again))
    {
        return End::Failed(
            TransferFailure::ResumeRefused {
                reason: ResumeRefusal::SourceChanged,
            },
            None,
            None,
        );
    }

    let (mut temporary, mut source, mut remote, mut ledger, mut written) = match prepared {
        Some(prepared) => {
            let written = prepared.written;
            job.progress(written, total);
            (
                prepared.ledger.partial.clone(),
                prepared.source,
                prepared.destination,
                prepared.ledger,
                written,
            )
        }
        None => {
            let temporary = remote_partial(&target, job.id);
            let source = match tokio::fs::File::open(local).await {
                Ok(file) => file,
                Err(_) => return End::Failed(TransferFailure::SourceUnreadable, None, None),
            };
            let remote = match sftp.session().create(&temporary).await {
                Ok(file) => file,
                Err(error) => return End::Failed(failure_of(&error), None, None),
            };
            let ledger = Ledger::fresh(job.id, request, identity.clone(), temporary.clone());
            (temporary, source, remote, ledger, 0)
        }
    };

    let mut buffer = vec![0u8; CHUNK];
    let mut reported = Instant::now();
    loop {
        match job.poll_interrupt() {
            Interrupt::Cancel => {
                if remote.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(remote);
                let (residue, resume) =
                    settle_remote(sftp.session(), &ledger, &temporary, true).await;
                return End::Cancelled(residue, resume);
            }
            Interrupt::Pause => {
                if remote.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(remote);
                drop(source);
                let hint = if ledger.confirmed_offset() > 0 {
                    ledger.persist_confirmed().await
                } else {
                    None
                };
                job.report(TransferUpdate::Paused {
                    transferred: hint.as_ref().map_or(0, |h| h.offset),
                    total,
                    resume: hint.clone(),
                });
                if !job.wait_while_paused().await {
                    let (residue, resume) =
                        settle_remote(sftp.session(), &ledger, &temporary, true).await;
                    return End::Cancelled(residue, resume);
                }
                let reopened = if let Some(resume_hint) = hint {
                    let current_identity = match local_identity(local).await {
                        Some(current) => current,
                        None => return End::Failed(TransferFailure::SourceUnreadable, None, None),
                    };
                    let mut resume_request = request.clone();
                    resume_request.resume = Some(resume_hint);
                    match prepare_upload(sftp, local, &current_identity, &resume_request).await {
                        Ok(Some(prepared)) => (
                            prepared.ledger.partial.clone(),
                            prepared.source,
                            prepared.destination,
                            prepared.ledger,
                            prepared.written,
                        ),
                        Ok(None) => {
                            return End::Failed(
                                TransferFailure::ResumeRefused {
                                    reason: ResumeRefusal::Unverifiable,
                                },
                                None,
                                None,
                            );
                        }
                        Err(end) => return end,
                    }
                } else {
                    let current_identity = match local_identity(local).await {
                        Some(current) => current,
                        None => return End::Failed(TransferFailure::SourceUnreadable, None, None),
                    };
                    let reopened_source = match tokio::fs::File::open(local).await {
                        Ok(file) => file,
                        Err(_) => {
                            return End::Failed(TransferFailure::SourceUnreadable, None, None);
                        }
                    };
                    let reopened_remote = match sftp.session().create(&temporary).await {
                        Ok(file) => file,
                        Err(error) => return End::Failed(failure_of(&error), None, None),
                    };
                    let _ = tokio::fs::remove_file(&ledger.record_path).await;
                    let fresh_ledger =
                        Ledger::fresh(job.id, request, current_identity, temporary.clone());
                    (temporary, reopened_source, reopened_remote, fresh_ledger, 0)
                };
                temporary = reopened.0;
                source = reopened.1;
                remote = reopened.2;
                ledger = reopened.3;
                written = reopened.4;
                job.report(TransferUpdate::Resumed);
                reported = Instant::now();
                continue;
            }
            Interrupt::None => {}
        }
        let read = match source.read(&mut buffer).await {
            Ok(read) => read,
            Err(_) => {
                if remote.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(remote);
                let keep = ledger.confirmed_offset() > 0;
                let (residue, resume) =
                    settle_remote(sftp.session(), &ledger, &temporary, keep).await;
                return End::Failed(TransferFailure::SourceUnreadable, residue, resume);
            }
        };
        if read == 0 {
            break;
        }
        if let Err(error) = remote.write_all(&buffer[..read]).await {
            drop(remote);
            let failure = write_failure(sftp.session(), &target_directory, &error).await;
            let keep = ledger.confirmed_offset() > 0;
            let (residue, resume) = settle_remote(sftp.session(), &ledger, &temporary, keep).await;
            return End::Failed(failure, residue, resume);
        }
        ledger.note(&buffer[..read]);
        written += read as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            // Drain the write pipeline only at checkpoint cadence rather than every 64 KiB
            // chunk so pipelined writes run at full throughput while every published
            // checkpoint remains durably acknowledged on the server.
            if let Err(error) = remote.flush().await {
                drop(remote);
                let failure = write_failure(sftp.session(), &target_directory, &error).await;
                let keep = ledger.confirmed_offset() > 0;
                let (residue, resume) =
                    settle_remote(sftp.session(), &ledger, &temporary, keep).await;
                return End::Failed(failure, residue, resume);
            }
            ledger.mark_confirmed();
            ledger.publish_confirmed(job).await;
            job.progress(written, total);
            reported = Instant::now();
        }
    }
    if let Err(error) = remote.flush().await {
        drop(remote);
        let failure = write_failure(sftp.session(), &target_directory, &error).await;
        let keep = ledger.confirmed_offset() > 0;
        let (residue, resume) = settle_remote(sftp.session(), &ledger, &temporary, keep).await;
        return End::Failed(failure, residue, resume);
    }
    ledger.mark_confirmed();
    ledger.publish_confirmed(job).await;
    job.progress(written, total);
    if let Err(error) = remote.shutdown().await {
        let failure = write_failure(sftp.session(), &target_directory, &error).await;
        let keep = ledger.confirmed_offset() > 0;
        let (residue, resume) = settle_remote(sftp.session(), &ledger, &temporary, keep).await;
        return End::Failed(failure, residue, resume);
    }

    match sftp.session().metadata(&temporary).await {
        Ok(metadata) if metadata.size.is_some_and(|size| size == written) => {}
        Ok(_) => {
            let (residue, _) = settle_remote(sftp.session(), &ledger, &temporary, false).await;
            return End::Failed(TransferFailure::FinalizeFailed, residue, None);
        }
        Err(error) => {
            let keep = ledger.confirmed_offset() > 0;
            let (residue, resume) = settle_remote(sftp.session(), &ledger, &temporary, keep).await;
            return End::Failed(failure_of(&error), residue, resume);
        }
    }

    match sftp.replace_remote(&temporary, &target, existing).await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&ledger.record_path).await;
            End::Completed(written)
        }
        Err(_) => {
            let (residue, resume) = settle_remote(sftp.session(), &ledger, &temporary, true).await;
            End::Failed(TransferFailure::FinalizeFailed, residue, resume)
        }
    }
}

/// Reads one remote file or directory into the local directory over SFTP.
async fn download(sftp: &mut TransferSftp, request: &TransferRequest, job: &mut Job) -> End {
    let source_path = request.source.clone();
    let metadata = match sftp.session().metadata(&source_path).await {
        Ok(metadata) => metadata,
        Err(error) => return End::Failed(failure_of(&error), None, None),
    };
    if metadata.is_dir() {
        if !request.recursive {
            return End::Failed(
                TransferFailure::Refused {
                    reason: "the source is a directory, not a file".to_owned(),
                },
                None,
                None,
            );
        }
        if request.resume.is_some() {
            return End::Failed(
                TransferFailure::ResumeRefused {
                    reason: ResumeRefusal::Unsupported,
                },
                None,
                None,
            );
        }
        return download_directory(sftp, request, job).await;
    }
    download_file(sftp, request, job).await
}

/// Reads one remote file into the local directory, under a temporary name first.
async fn download_file(sftp: &mut TransferSftp, request: &TransferRequest, job: &mut Job) -> End {
    let source_path = request.source.clone();
    let identity = match remote_identity(sftp.session(), &source_path).await {
        Ok(identity) => identity,
        Err(failure) => return End::Failed(failure, None, None),
    };
    let total = Some(identity.size);
    let prepared = match prepare_download(sftp, &identity, request).await {
        Ok(prepared) => prepared,
        Err(end) => return end,
    };
    let target = PathBuf::from(&request.destination);
    let existing = tokio::fs::metadata(&target).await.is_ok();
    match ask_about_target(existing, total, job).await {
        Question::Replace => {}
        Question::Stop(end) => return end,
    }
    if request.resume.is_some() {
        match remote_identity(sftp.session(), &source_path).await {
            Ok(again) if identity_matches(&identity, &again) => {}
            _ => {
                return End::Failed(
                    TransferFailure::ResumeRefused {
                        reason: ResumeRefusal::SourceChanged,
                    },
                    None,
                    None,
                );
            }
        }
    }

    let (mut temporary, mut remote, mut destination, mut ledger, mut written) = match prepared {
        Some(prepared) => {
            let written = prepared.written;
            job.progress(written, total);
            (
                PathBuf::from(&prepared.ledger.partial),
                prepared.source,
                prepared.destination,
                prepared.ledger,
                written,
            )
        }
        None => {
            let temporary = local_partial(&target, job.id);
            let destination = match tokio::fs::File::create(&temporary).await {
                Ok(file) => file,
                Err(_) => return End::Failed(TransferFailure::DestinationUnwritable, None, None),
            };
            let remote = match sftp.session().open(&source_path).await {
                Ok(file) => file,
                Err(error) => {
                    let residue = discard_local(&temporary).await;
                    return End::Failed(failure_of(&error), residue, None);
                }
            };
            let ledger = Ledger::fresh(
                job.id,
                request,
                identity.clone(),
                temporary.display().to_string(),
            );
            (temporary, remote, destination, ledger, 0)
        }
    };

    let mut buffer = vec![0u8; CHUNK];
    let mut reported = Instant::now();
    loop {
        match job.poll_interrupt() {
            Interrupt::Cancel => {
                if destination.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(destination);
                let (residue, resume) = settle_local(&ledger, &temporary, true).await;
                return End::Cancelled(residue, resume);
            }
            Interrupt::Pause => {
                if destination.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(destination);
                drop(remote);
                let hint = if ledger.confirmed_offset() > 0 {
                    ledger.persist_confirmed().await
                } else {
                    None
                };
                job.report(TransferUpdate::Paused {
                    transferred: hint.as_ref().map_or(0, |h| h.offset),
                    total,
                    resume: hint.clone(),
                });
                if !job.wait_while_paused().await {
                    let (residue, resume) = settle_local(&ledger, &temporary, true).await;
                    return End::Cancelled(residue, resume);
                }
                let reopened = if let Some(resume_hint) = hint {
                    let current_identity = match remote_identity(sftp.session(), &source_path).await
                    {
                        Ok(current) => current,
                        Err(failure) => return End::Failed(failure, None, None),
                    };
                    let mut resume_request = request.clone();
                    resume_request.resume = Some(resume_hint);
                    match prepare_download(sftp, &current_identity, &resume_request).await {
                        Ok(Some(prepared)) => (
                            PathBuf::from(&prepared.ledger.partial),
                            prepared.source,
                            prepared.destination,
                            prepared.ledger,
                            prepared.written,
                        ),
                        Ok(None) => {
                            return End::Failed(
                                TransferFailure::ResumeRefused {
                                    reason: ResumeRefusal::Unverifiable,
                                },
                                None,
                                None,
                            );
                        }
                        Err(end) => return end,
                    }
                } else {
                    let current_identity = match remote_identity(sftp.session(), &source_path).await
                    {
                        Ok(current) => current,
                        Err(failure) => return End::Failed(failure, None, None),
                    };
                    let reopened_dest = match tokio::fs::File::create(&temporary).await {
                        Ok(file) => file,
                        Err(_) => {
                            return End::Failed(TransferFailure::DestinationUnwritable, None, None);
                        }
                    };
                    let reopened_remote = match sftp.session().open(&source_path).await {
                        Ok(file) => file,
                        Err(error) => {
                            let residue = discard_local(&temporary).await;
                            return End::Failed(failure_of(&error), residue, None);
                        }
                    };
                    let _ = tokio::fs::remove_file(&ledger.record_path).await;
                    let fresh_ledger = Ledger::fresh(
                        job.id,
                        request,
                        current_identity,
                        temporary.display().to_string(),
                    );
                    (temporary, reopened_remote, reopened_dest, fresh_ledger, 0)
                };
                temporary = reopened.0;
                remote = reopened.1;
                destination = reopened.2;
                ledger = reopened.3;
                written = reopened.4;
                job.report(TransferUpdate::Resumed);
                reported = Instant::now();
                continue;
            }
            Interrupt::None => {}
        }
        let read = match remote.read(&mut buffer).await {
            Ok(read) => read,
            Err(error) => {
                if destination.flush().await.is_ok() {
                    ledger.mark_confirmed();
                }
                drop(destination);
                let keep = ledger.confirmed_offset() > 0;
                let (residue, resume) = settle_local(&ledger, &temporary, keep).await;
                return End::Failed(io_failure(&error), residue, resume);
            }
        };
        if read == 0 {
            break;
        }
        if destination.write_all(&buffer[..read]).await.is_err() {
            drop(destination);
            let keep = ledger.confirmed_offset() > 0;
            let (residue, resume) = settle_local(&ledger, &temporary, keep).await;
            return End::Failed(TransferFailure::DestinationUnwritable, residue, resume);
        }
        ledger.note(&buffer[..read]);
        written += read as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            if destination.flush().await.is_err() {
                drop(destination);
                let keep = ledger.confirmed_offset() > 0;
                let (residue, resume) = settle_local(&ledger, &temporary, keep).await;
                return End::Failed(TransferFailure::DestinationUnwritable, residue, resume);
            }
            ledger.mark_confirmed();
            ledger.publish_confirmed(job).await;
            job.progress(written, total);
            reported = Instant::now();
        }
    }
    if destination.flush().await.is_err() || destination.set_len(written).await.is_err() {
        drop(destination);
        let (residue, resume) = settle_local(&ledger, &temporary, false).await;
        return End::Failed(TransferFailure::DestinationUnwritable, residue, resume);
    }
    ledger.mark_confirmed();
    ledger.publish_confirmed(job).await;
    job.progress(written, total);
    drop(destination);

    match replace_local(&temporary, &target, existing).await {
        Ok(()) => {
            let _ = tokio::fs::remove_file(&ledger.record_path).await;
            End::Completed(written)
        }
        Err(_) => {
            let (residue, resume) = settle_local(&ledger, &temporary, true).await;
            End::Failed(TransferFailure::FinalizeFailed, residue, resume)
        }
    }
}

/// Replaces `target` with `temporary`, preferring atomic rename on Unix and falling back
/// to remove+rename on platforms (such as Windows) where rename cannot replace an existing file.
async fn replace_local(temporary: &Path, target: &Path, existing: bool) -> std::io::Result<()> {
    match tokio::fs::rename(temporary, target).await {
        Ok(()) => Ok(()),
        Err(error) if existing => {
            tokio::fs::remove_file(target).await?;
            tokio::fs::rename(temporary, target)
                .await
                .map_err(|_| error)
        }
        Err(error) => Err(error),
    }
}

/// Iteratively uploads a local directory tree over native SFTP, preserving empty
/// directories, detecting active-ancestor symlink cycles (without false positives on
/// acyclic sibling symlinks), blocking writes under conflicting/failed target
/// directories, responding to cancellation, and explicitly reporting per-entry failures.
async fn upload_directory(
    sftp: &mut TransferSftp,
    local_root: &Path,
    request: &TransferRequest,
    job: &mut Job,
) -> End {
    enum LocalWalkFrame {
        Enter {
            local_dir: PathBuf,
            remote_dir: String,
        },
        Exit {
            canonical: PathBuf,
            #[cfg(unix)]
            inode: Option<(u64, u64)>,
        },
    }

    let remote_root = request.destination.clone();
    let mut active_paths: HashSet<PathBuf> = HashSet::new();
    #[cfg(unix)]
    let mut active_inodes: HashSet<(u64, u64)> = HashSet::new();

    let mut dirs_to_create: Vec<String> = Vec::new();
    let mut files_to_copy: Vec<(PathBuf, String, u64)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut total_bytes: u64 = 0;

    let mut stack: Vec<LocalWalkFrame> = vec![LocalWalkFrame::Enter {
        local_dir: local_root.to_path_buf(),
        remote_dir: remote_root.clone(),
    }];
    while let Some(frame) = stack.pop() {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        let (local_dir, remote_dir) = match frame {
            LocalWalkFrame::Exit {
                canonical,
                #[cfg(unix)]
                inode,
            } => {
                active_paths.remove(&canonical);
                #[cfg(unix)]
                if let Some(id) = inode {
                    active_inodes.remove(&id);
                }
                continue;
            }
            LocalWalkFrame::Enter {
                local_dir,
                remote_dir,
            } => (local_dir, remote_dir),
        };

        let is_root = local_dir == local_root;
        let canonical = match tokio::fs::canonicalize(&local_dir).await {
            Ok(canonical) => {
                if active_paths.contains(&canonical) {
                    errors.push(format!("symlink loop skipped: {}", local_dir.display()));
                    continue;
                }
                canonical
            }
            Err(error) => {
                if is_root {
                    return End::Failed(TransferFailure::SourceUnreadable, None, None);
                }
                errors.push(format!("{}: {error}", local_dir.display()));
                continue;
            }
        };
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            let id = tokio::fs::metadata(&local_dir)
                .await
                .ok()
                .map(|meta| (meta.dev(), meta.ino()));
            if let Some(id) = id
                && active_inodes.contains(&id)
            {
                errors.push(format!("symlink loop skipped: {}", local_dir.display()));
                continue;
            }
            id
        };

        let mut read_dir = match tokio::fs::read_dir(&local_dir).await {
            Ok(entries) => entries,
            Err(error) => {
                if is_root {
                    return End::Failed(TransferFailure::SourceUnreadable, None, None);
                }
                errors.push(format!("{}: {error}", local_dir.display()));
                continue;
            }
        };

        active_paths.insert(canonical.clone());
        #[cfg(unix)]
        if let Some(id) = inode {
            active_inodes.insert(id);
        }
        stack.push(LocalWalkFrame::Exit {
            canonical,
            #[cfg(unix)]
            inode,
        });
        dirs_to_create.push(remote_dir.clone());

        let mut children: Vec<(String, PathBuf)> = Vec::new();
        loop {
            if job.interrupted() {
                return End::Cancelled(None, None);
            }
            match read_dir.next_entry().await {
                Ok(Some(entry)) => {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if is_single_name(&name) {
                        children.push((name, entry.path()));
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    errors.push(format!("{}: {error}", local_dir.display()));
                    break;
                }
            }
        }
        children.sort_by(|left, right| left.0.cmp(&right.0));

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        for (name, child_local) in children {
            let child_remote = join_path(&remote_dir, &name);
            let sym_meta = match tokio::fs::symlink_metadata(&child_local).await {
                Ok(meta) => meta,
                Err(error) => {
                    errors.push(format!("{}: {error}", child_local.display()));
                    continue;
                }
            };
            let file_type = sym_meta.file_type();
            if file_type.is_symlink() {
                let target_meta = match tokio::fs::metadata(&child_local).await {
                    Ok(meta) => meta,
                    Err(error) => {
                        errors.push(format!("broken symlink {}: {error}", child_local.display()));
                        continue;
                    }
                };
                if target_meta.is_dir() {
                    match tokio::fs::canonicalize(&child_local).await {
                        Ok(target_canonical) if active_paths.contains(&target_canonical) => {
                            errors.push(format!("symlink loop skipped: {}", child_local.display()));
                        }
                        Ok(_) => subdirs.push((child_local, child_remote)),
                        Err(error) => {
                            errors.push(format!("{}: {error}", child_local.display()));
                        }
                    }
                } else if target_meta.is_file() {
                    total_bytes = total_bytes.saturating_add(target_meta.len());
                    files_to_copy.push((child_local, child_remote, target_meta.len()));
                } else {
                    errors.push(format!("unsupported entry: {}", child_local.display()));
                }
            } else if file_type.is_dir() {
                subdirs.push((child_local, child_remote));
            } else if file_type.is_file() {
                total_bytes = total_bytes.saturating_add(sym_meta.len());
                files_to_copy.push((child_local, child_remote, sym_meta.len()));
            } else {
                errors.push(format!("unsupported entry: {}", child_local.display()));
            }
        }
        // Push in reverse so lexicographically earlier subdirectories are popped first
        // while still running before this directory's Exit frame.
        for (child_local, child_remote) in subdirs.into_iter().rev() {
            stack.push(LocalWalkFrame::Enter {
                local_dir: child_local,
                remote_dir: child_remote,
            });
        }
    }

    let existing = sftp.session().symlink_metadata(&remote_root).await.is_ok();
    match ask_about_target(existing, Some(total_bytes), job).await {
        Question::Replace => {}
        Question::Stop(end) => return end,
    }

    let mut failed_remote_dirs: HashSet<String> = HashSet::new();
    for remote_dir in &dirs_to_create {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        if has_failed_remote_ancestor(&failed_remote_dirs, remote_dir) {
            failed_remote_dirs.insert(shellune_core::normalize_path(remote_dir));
            continue;
        }
        match ensure_remote_dir(sftp.session(), remote_dir).await {
            Ok(()) => {}
            Err(TransferFailure::ConnectionLost) => {
                return End::Failed(TransferFailure::ConnectionLost, None, None);
            }
            Err(failure) => {
                failed_remote_dirs.insert(shellune_core::normalize_path(remote_dir));
                errors.push(format!("{remote_dir}: {failure}"));
            }
        }
    }

    let mut transferred: u64 = 0;
    let mut reported = Instant::now();
    job.progress(0, Some(total_bytes));

    for (index, (local_file, remote_file, _size)) in files_to_copy.iter().enumerate() {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        if has_failed_remote_ancestor(&failed_remote_dirs, remote_file) {
            continue;
        }
        match upload_directory_file(
            sftp,
            local_file,
            remote_file,
            job,
            index,
            &mut transferred,
            total_bytes,
            &mut reported,
        )
        .await
        {
            Ok(()) => {}
            Err(DirFileOutcome::Cancelled) => return End::Cancelled(None, None),
            Err(DirFileOutcome::Failed(TransferFailure::ConnectionLost)) => {
                return End::Failed(TransferFailure::ConnectionLost, None, None);
            }
            Err(DirFileOutcome::Failed(failure)) => {
                errors.push(format!("{remote_file}: {failure}"));
            }
        }
    }

    job.progress(transferred, Some(total_bytes));
    if errors.is_empty() {
        End::Completed(transferred)
    } else {
        End::Failed(
            TransferFailure::Refused {
                reason: summarize_dir_errors(&errors),
            },
            None,
            None,
        )
    }
}

/// Iteratively downloads a remote directory tree over native SFTP, preserving empty
/// directories, detecting active-ancestor symlink cycles (without false positives on
/// acyclic sibling symlinks), blocking writes under conflicting/failed target
/// directories, responding to cancellation, and explicitly reporting per-entry failures.
async fn download_directory(
    sftp: &mut TransferSftp,
    request: &TransferRequest,
    job: &mut Job,
) -> End {
    enum RemoteWalkFrame {
        Enter {
            remote_dir: String,
            local_dir: PathBuf,
        },
        Exit {
            canonical: String,
        },
    }

    let remote_root = request.source.clone();
    let local_root = PathBuf::from(&request.destination);
    let mut active_remote: HashSet<String> = HashSet::new();
    let mut dirs_to_create: Vec<PathBuf> = Vec::new();
    let mut files_to_copy: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut total_bytes: u64 = 0;

    let mut stack: Vec<RemoteWalkFrame> = vec![RemoteWalkFrame::Enter {
        remote_dir: remote_root.clone(),
        local_dir: local_root.clone(),
    }];
    while let Some(frame) = stack.pop() {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        let (remote_dir, local_dir) = match frame {
            RemoteWalkFrame::Exit { canonical } => {
                active_remote.remove(&canonical);
                continue;
            }
            RemoteWalkFrame::Enter {
                remote_dir,
                local_dir,
            } => (remote_dir, local_dir),
        };

        let is_root = remote_dir == remote_root;
        let canonical = match sftp.session().canonicalize(&remote_dir).await {
            Ok(canonical) => {
                if active_remote.contains(&canonical) {
                    errors.push(format!("symlink loop skipped: {remote_dir}"));
                    continue;
                }
                canonical
            }
            Err(error) => {
                let failure = failure_of(&error);
                if failure.is_connection_lost() {
                    return End::Failed(TransferFailure::ConnectionLost, None, None);
                }
                if is_root {
                    return End::Failed(failure, None, None);
                }
                errors.push(format!("{remote_dir}: {failure}"));
                continue;
            }
        };

        let read_dir = match sftp.session().read_dir(&remote_dir).await {
            Ok(entries) => entries,
            Err(error) => {
                let failure = failure_of(&error);
                if failure.is_connection_lost() {
                    return End::Failed(TransferFailure::ConnectionLost, None, None);
                }
                if is_root {
                    return End::Failed(failure, None, None);
                }
                errors.push(format!("{remote_dir}: {failure}"));
                continue;
            }
        };

        active_remote.insert(canonical.clone());
        stack.push(RemoteWalkFrame::Exit { canonical });
        dirs_to_create.push(local_dir.clone());

        let mut children: Vec<(String, FileType, Option<u64>)> = read_dir
            .filter_map(|entry| {
                let name = entry.file_name();
                if !is_single_name(&name) {
                    return None;
                }
                let meta = entry.metadata();
                Some((name, meta.file_type(), meta.size))
            })
            .collect();
        children.sort_by(|left, right| left.0.cmp(&right.0));

        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        for (name, file_type, size) in children {
            if job.interrupted() {
                return End::Cancelled(None, None);
            }
            if !is_safe_local_component(&name) {
                errors.push(format!(
                    "unsafe entry name skipped: {}",
                    join_path(&remote_dir, &name)
                ));
                continue;
            }
            let child_remote = join_path(&remote_dir, &name);
            let child_local = local_dir.join(&name);
            match file_type {
                FileType::Dir => subdirs.push((child_remote, child_local)),
                FileType::File => {
                    let len = size.unwrap_or(0);
                    total_bytes = total_bytes.saturating_add(len);
                    files_to_copy.push((child_remote, child_local, len));
                }
                FileType::Symlink => match sftp.session().metadata(&child_remote).await {
                    Ok(target_meta) if target_meta.is_dir() => {
                        match sftp.session().canonicalize(&child_remote).await {
                            Ok(target_canonical) if active_remote.contains(&target_canonical) => {
                                errors.push(format!("symlink loop skipped: {child_remote}"));
                            }
                            Ok(_) => subdirs.push((child_remote, child_local)),
                            Err(error) => {
                                let failure = failure_of(&error);
                                if failure.is_connection_lost() {
                                    return End::Failed(
                                        TransferFailure::ConnectionLost,
                                        None,
                                        None,
                                    );
                                }
                                errors.push(format!("{child_remote}: {failure}"));
                            }
                        }
                    }
                    Ok(target_meta) if target_meta.is_regular() => {
                        let len = target_meta.size.unwrap_or(0);
                        total_bytes = total_bytes.saturating_add(len);
                        files_to_copy.push((child_remote, child_local, len));
                    }
                    Ok(_) => {
                        errors.push(format!("unsupported entry: {child_remote}"));
                    }
                    Err(error) => {
                        let failure = failure_of(&error);
                        if failure.is_connection_lost() {
                            return End::Failed(TransferFailure::ConnectionLost, None, None);
                        }
                        errors.push(format!("broken symlink {child_remote}: {failure}"));
                    }
                },
                FileType::Other => {
                    errors.push(format!("unsupported entry: {child_remote}"));
                }
            }
        }
        for (child_remote, child_local) in subdirs.into_iter().rev() {
            stack.push(RemoteWalkFrame::Enter {
                remote_dir: child_remote,
                local_dir: child_local,
            });
        }
    }

    let existing = tokio::fs::symlink_metadata(&local_root).await.is_ok();
    match ask_about_target(existing, Some(total_bytes), job).await {
        Question::Replace => {}
        Question::Stop(end) => return end,
    }

    let mut failed_local_dirs: HashSet<PathBuf> = HashSet::new();
    for local_dir in &dirs_to_create {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        if has_failed_local_ancestor(&failed_local_dirs, local_dir) {
            failed_local_dirs.insert(local_dir.clone());
            continue;
        }
        match tokio::fs::symlink_metadata(local_dir).await {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                failed_local_dirs.insert(local_dir.clone());
                errors.push(format!(
                    "{}: exists and is not a directory",
                    local_dir.display()
                ));
            }
            Err(_) => {
                let created = if local_dir == &local_root {
                    tokio::fs::create_dir_all(local_dir).await
                } else {
                    tokio::fs::create_dir(local_dir).await
                };
                if let Err(error) = created {
                    failed_local_dirs.insert(local_dir.clone());
                    errors.push(format!("{}: {error}", local_dir.display()));
                }
            }
        }
    }

    let mut transferred: u64 = 0;
    let mut reported = Instant::now();
    job.progress(0, Some(total_bytes));

    for (index, (remote_file, local_file, _size)) in files_to_copy.iter().enumerate() {
        if job.interrupted() {
            return End::Cancelled(None, None);
        }
        if has_failed_local_ancestor(&failed_local_dirs, local_file) {
            continue;
        }
        match download_directory_file(
            sftp.session(),
            remote_file,
            local_file,
            job,
            index,
            &mut transferred,
            total_bytes,
            &mut reported,
        )
        .await
        {
            Ok(()) => {}
            Err(DirFileOutcome::Cancelled) => return End::Cancelled(None, None),
            Err(DirFileOutcome::Failed(TransferFailure::ConnectionLost)) => {
                return End::Failed(TransferFailure::ConnectionLost, None, None);
            }
            Err(DirFileOutcome::Failed(failure)) => {
                errors.push(format!("{remote_file}: {failure}"));
            }
        }
    }

    job.progress(transferred, Some(total_bytes));
    if errors.is_empty() {
        End::Completed(transferred)
    } else {
        End::Failed(
            TransferFailure::Refused {
                reason: summarize_dir_errors(&errors),
            },
            None,
            None,
        )
    }
}

fn has_failed_remote_ancestor(failed: &HashSet<String>, path: &str) -> bool {
    if failed.is_empty() {
        return false;
    }
    let mut current = Some(shellune_core::normalize_path(path));
    while let Some(dir) = current {
        if failed.contains(&dir) {
            return true;
        }
        current = parent_path(&dir);
    }
    false
}

fn has_failed_local_ancestor(failed: &HashSet<PathBuf>, path: &Path) -> bool {
    if failed.is_empty() {
        return false;
    }
    path.ancestors().any(|ancestor| failed.contains(ancestor))
}

enum DirFileOutcome {
    Cancelled,
    Failed(TransferFailure),
}

async fn ensure_remote_dir(session: &SftpSession, remote_dir: &str) -> Result<(), TransferFailure> {
    match session.symlink_metadata(remote_dir).await {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(TransferFailure::Refused {
            reason: "target exists and is not a directory".to_owned(),
        }),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            session.create_dir(remote_dir).await.map_err(|error| {
                // Re-check in case another task created it concurrently.
                failure_of(&error)
            })
        }
        Err(error) => Err(failure_of(&error)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_directory_file(
    sftp: &mut TransferSftp,
    local_file: &Path,
    remote_file: &str,
    job: &mut Job,
    index: usize,
    transferred: &mut u64,
    total_bytes: u64,
    reported: &mut Instant,
) -> Result<(), DirFileOutcome> {
    let mut source = tokio::fs::File::open(local_file)
        .await
        .map_err(|_| DirFileOutcome::Failed(TransferFailure::SourceUnreadable))?;
    let target_dir = parent_path(remote_file).unwrap_or_else(|| "/".to_owned());
    let temp_name = format!("{PARTIAL_PREFIX}{}-{index}", job.id);
    let temporary = join_path(&target_dir, &temp_name);
    let existing = match sftp.session().symlink_metadata(remote_file).await {
        Ok(meta) if meta.is_dir() => {
            return Err(DirFileOutcome::Failed(TransferFailure::Refused {
                reason: "target exists and is a directory".to_owned(),
            }));
        }
        Ok(_) => true,
        Err(_) => false,
    };
    let mut remote = sftp
        .session()
        .create(&temporary)
        .await
        .map_err(|error| DirFileOutcome::Failed(failure_of(&error)))?;

    let mut buffer = vec![0u8; CHUNK];
    let mut file_written: u64 = 0;
    loop {
        if job.interrupted() {
            drop(remote);
            let _ = sftp.session().remove_file(&temporary).await;
            return Err(DirFileOutcome::Cancelled);
        }
        let read = match source.read(&mut buffer).await {
            Ok(read) => read,
            Err(_) => {
                drop(remote);
                let _ = sftp.session().remove_file(&temporary).await;
                return Err(DirFileOutcome::Failed(TransferFailure::SourceUnreadable));
            }
        };
        if read == 0 {
            break;
        }
        if let Err(error) = remote.write_all(&buffer[..read]).await {
            drop(remote);
            let failure = write_failure(sftp.session(), &target_dir, &error).await;
            let _ = sftp.session().remove_file(&temporary).await;
            return Err(DirFileOutcome::Failed(failure));
        }
        file_written += read as u64;
        *transferred += read as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            job.progress(*transferred, Some(total_bytes));
            *reported = Instant::now();
        }
    }
    if let Err(error) = remote.flush().await {
        drop(remote);
        let failure = write_failure(sftp.session(), &target_dir, &error).await;
        let _ = sftp.session().remove_file(&temporary).await;
        return Err(DirFileOutcome::Failed(failure));
    }
    if let Err(error) = remote.shutdown().await {
        let failure = write_failure(sftp.session(), &target_dir, &error).await;
        let _ = sftp.session().remove_file(&temporary).await;
        return Err(DirFileOutcome::Failed(failure));
    }
    match sftp.session().metadata(&temporary).await {
        Ok(meta) if meta.size == Some(file_written) => {}
        Ok(_) => {
            let _ = sftp.session().remove_file(&temporary).await;
            return Err(DirFileOutcome::Failed(TransferFailure::FinalizeFailed));
        }
        Err(error) => {
            let _ = sftp.session().remove_file(&temporary).await;
            return Err(DirFileOutcome::Failed(failure_of(&error)));
        }
    }
    if let Err(error) = sftp.replace_remote(&temporary, remote_file, existing).await {
        let _ = sftp.session().remove_file(&temporary).await;
        return Err(DirFileOutcome::Failed(failure_of(&error)));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_directory_file(
    session: &SftpSession,
    remote_file: &str,
    local_file: &Path,
    job: &mut Job,
    index: usize,
    transferred: &mut u64,
    total_bytes: u64,
    reported: &mut Instant,
) -> Result<(), DirFileOutcome> {
    let existing = match tokio::fs::symlink_metadata(local_file).await {
        Ok(meta) if meta.is_dir() => {
            return Err(DirFileOutcome::Failed(TransferFailure::Refused {
                reason: "local target exists and is a directory".to_owned(),
            }));
        }
        Ok(_) => true,
        Err(_) => false,
    };
    let mut remote = session
        .open(remote_file)
        .await
        .map_err(|error| DirFileOutcome::Failed(failure_of(&error)))?;
    let temp_name = format!("{PARTIAL_PREFIX}{}-{index}", job.id);
    let temporary = match local_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(&temp_name),
        _ => PathBuf::from(&temp_name),
    };
    let mut dest = tokio::fs::File::create(&temporary)
        .await
        .map_err(|_| DirFileOutcome::Failed(TransferFailure::DestinationUnwritable))?;

    let mut buffer = vec![0u8; CHUNK];
    let mut file_written: u64 = 0;
    loop {
        if job.interrupted() {
            drop(dest);
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(DirFileOutcome::Cancelled);
        }
        let read = match remote.read(&mut buffer).await {
            Ok(read) => read,
            Err(error) => {
                drop(dest);
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(DirFileOutcome::Failed(io_failure(&error)));
            }
        };
        if read == 0 {
            break;
        }
        if dest.write_all(&buffer[..read]).await.is_err() {
            drop(dest);
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(DirFileOutcome::Failed(
                TransferFailure::DestinationUnwritable,
            ));
        }
        file_written += read as u64;
        *transferred += read as u64;
        if reported.elapsed() >= PROGRESS_INTERVAL {
            job.progress(*transferred, Some(total_bytes));
            *reported = Instant::now();
        }
    }
    if dest.flush().await.is_err() || dest.set_len(file_written).await.is_err() {
        drop(dest);
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(DirFileOutcome::Failed(
            TransferFailure::DestinationUnwritable,
        ));
    }
    drop(dest);
    if replace_local(&temporary, local_file, existing)
        .await
        .is_err()
    {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(DirFileOutcome::Failed(TransferFailure::FinalizeFailed));
    }
    Ok(())
}

fn is_safe_local_component(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    let mut chars = name.chars();
    if chars.next().is_some_and(|ch| ch.is_ascii_alphabetic()) && chars.next() == Some(':') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn summarize_dir_errors(errors: &[String]) -> String {
    let shown: Vec<&str> = errors
        .iter()
        .take(MAX_DIR_ERROR_ITEMS)
        .map(String::as_str)
        .collect();
    if errors.len() > MAX_DIR_ERROR_ITEMS {
        format!(
            "{} entry error(s): {}; (+{} more)",
            errors.len(),
            shown.join("; "),
            errors.len() - MAX_DIR_ERROR_ITEMS
        )
    } else {
        format!("{} entry error(s): {}", errors.len(), shown.join("; "))
    }
}

/// Asks about an existing target when there is one, and reports the start otherwise.
pub(crate) async fn ask_about_target(
    existing: bool,
    total: Option<u64>,
    job: &mut Job,
) -> Question {
    if !existing {
        job.report(TransferUpdate::Started);
        return Question::Replace;
    }
    job.report(TransferUpdate::TargetExists { total });
    match job.decide().await {
        Decision::Replace => {
            job.report(TransferUpdate::OverwriteConfirmed);
            Question::Replace
        }
        // Keeping the existing file is the transfer ending without writing it: the
        // target is untouched, and the report says the transfer was cancelled rather
        // than completed.
        Decision::Keep | Decision::Cancel => Question::Stop(End::Cancelled(None, None)),
    }
}

async fn prepare_upload(
    sftp: &mut TransferSftp,
    local: &Path,
    identity: &SourceIdentity,
    request: &TransferRequest,
) -> Result<Option<Prepared<tokio::fs::File, russh_sftp::client::fs::File>>, End> {
    let Some(hint) = &request.resume else {
        return Ok(None);
    };
    match open_upload_resume(sftp, local, identity, request, hint).await {
        Ok(prepared) => Ok(Some(prepared)),
        Err(reason) => {
            if matches!(
                reason,
                ResumeRefusal::SourceChanged | ResumeRefusal::PartialDamaged
            ) {
                let _ = discard_remote(sftp.session(), &hint.partial).await;
                let _ = tokio::fs::remove_file(&hint.record).await;
            }
            Err(End::Failed(
                TransferFailure::ResumeRefused { reason },
                None,
                None,
            ))
        }
    }
}

/// Maps an SFTP error from remote resume verification to a `ResumeRefusal` without
/// deleting intact partial files on transient transport/timeout errors.
fn classify_resume_sftp_error(error: &SftpError, missing_refusal: ResumeRefusal) -> ResumeRefusal {
    match error {
        SftpError::Status(status)
            if matches!(status.status_code, StatusCode::NoSuchFile | StatusCode::Eof) =>
        {
            missing_refusal
        }
        _ => ResumeRefusal::Unverifiable,
    }
}

/// Verifies a remote file against `record` using the server-side `check-file-name`
/// extension (0 data bytes read over the network). Returns `Ok(true)` when verified by
/// the extension, `Ok(false)` when the server does not support the extension (caller
/// should fall back to bounded anchor reads), `Err(mismatch)` when verified to differ or
/// missing on the server, or `Err(ResumeRefusal::Unverifiable)` on transient transport
/// errors so intact partial files are preserved.
async fn verify_remote_via_check_file(
    ext: &SftpExtensions,
    path: &str,
    record: &PartialRecord,
    mismatch: ResumeRefusal,
) -> Result<bool, ResumeRefusal> {
    if !ext.supports_check_file_sha256() {
        return Ok(false);
    }
    if is_sha256_hex(&record.prefix_sha256) {
        match ext
            .check_file_sha256(path, 0, record.confirmed_offset)
            .await
        {
            Ok(Some(remote_hash)) => {
                if remote_hash != record.prefix_sha256 {
                    return Err(mismatch);
                }
                return Ok(true);
            }
            Ok(None) => return Ok(false),
            Err(error) => return Err(classify_resume_sftp_error(&error, mismatch)),
        }
    }
    if let (Some(expected_head), Some(expected_tail)) =
        (record.head_sha256.as_deref(), record.tail_sha256.as_deref())
    {
        let head_len = record.confirmed_offset.min(ANCHOR_LEN);
        match ext.check_file_sha256(path, 0, head_len).await {
            Ok(Some(remote_head)) => {
                if remote_head != expected_head {
                    return Err(mismatch);
                }
            }
            Ok(None) => return Ok(false),
            Err(error) => return Err(classify_resume_sftp_error(&error, mismatch)),
        }
        if record.confirmed_offset > ANCHOR_LEN {
            let tail_start = record.confirmed_offset - ANCHOR_LEN;
            match ext.check_file_sha256(path, tail_start, ANCHOR_LEN).await {
                Ok(Some(remote_tail)) => {
                    if remote_tail != expected_tail {
                        return Err(mismatch);
                    }
                }
                Ok(None) => return Ok(false),
                Err(error) => return Err(classify_resume_sftp_error(&error, mismatch)),
            }
        }
        return Ok(true);
    }
    Ok(false)
}

async fn open_upload_resume(
    sftp: &mut TransferSftp,
    local: &Path,
    identity: &SourceIdentity,
    request: &TransferRequest,
    hint: &ResumeHint,
) -> Result<Prepared<tokio::fs::File, russh_sftp::client::fs::File>, ResumeRefusal> {
    let record = load_matching_record(hint, request).await?;
    assess_identity(
        &record,
        identity.size,
        identity.modified_unix,
        identity.content_sha256.as_deref(),
    )?;
    let partial_len = remote_len(sftp.session(), &hint.partial).await?;
    if partial_len < record.confirmed_offset || partial_len > record.source_size {
        return Err(ResumeRefusal::PartialDamaged);
    }

    let (mut source, head_hasher, tail_window, prefix_hasher) =
        if let (Some(expected_head), Some(expected_tail)) =
            (record.head_sha256.as_deref(), record.tail_sha256.as_deref())
        {
            // Fast bounded resume: verify <= 128 KiB head/tail anchors locally, and on
            // the remote side prefer server-side check-file-name (0 data bytes) or else
            // read <= 128 KiB bounded anchors via RawSftpSession without prefetch.
            let local_anchors = read_local_anchors(local, record.confirmed_offset)
                .await
                .ok_or(ResumeRefusal::Unverifiable)?;
            if local_anchors.head_sha256 != expected_head
                || local_anchors.tail_sha256 != expected_tail
            {
                return Err(ResumeRefusal::SourceChanged);
            }
            let checked_by_ext = if let Some(ext) = sftp.extensions().await {
                verify_remote_via_check_file(
                    ext,
                    &hint.partial,
                    &record,
                    ResumeRefusal::PartialDamaged,
                )
                .await?
            } else {
                false
            };
            if !checked_by_ext {
                let remote_anchors = if let Some(ext) = sftp.extensions().await {
                    ext.read_anchors(&hint.partial, record.confirmed_offset)
                        .await
                        .map_err(|error| {
                            classify_resume_sftp_error(&error, ResumeRefusal::PartialDamaged)
                        })?
                } else {
                    read_remote_anchors_fallback(
                        sftp.session(),
                        &hint.partial,
                        record.confirmed_offset,
                    )
                    .await
                    .ok_or(ResumeRefusal::PartialDamaged)?
                };
                if remote_anchors.head_sha256 != expected_head
                    || remote_anchors.tail_sha256 != expected_tail
                {
                    return Err(ResumeRefusal::PartialDamaged);
                }
            }
            let mut source = tokio::fs::File::open(local)
                .await
                .map_err(|_| ResumeRefusal::Unverifiable)?;
            source
                .seek(SeekFrom::Start(record.confirmed_offset))
                .await
                .map_err(|_| ResumeRefusal::Unsupported)?;
            let head = HeadHasher::from_resumed(
                record.confirmed_offset,
                &local_anchors.head_bytes,
                expected_head.to_owned(),
            );
            let tail = TailWindow::from_bytes(&local_anchors.tail_bytes);
            (source, head, tail, None)
        } else {
            // Backward compatibility with legacy checkpoints containing only prefix_sha256.
            let partial_hash =
                hash_remote_prefix(sftp.session(), &hint.partial, record.confirmed_offset)
                    .await
                    .ok_or(ResumeRefusal::PartialDamaged)?;
            let mut source = tokio::fs::File::open(local)
                .await
                .map_err(|_| ResumeRefusal::Unverifiable)?;
            let mut hasher = Sha256::new();
            let mut head = HeadHasher::new();
            let mut tail = TailWindow::new();
            if !absorb_with_anchors(
                &mut source,
                &mut hasher,
                &mut head,
                &mut tail,
                record.confirmed_offset,
            )
            .await
            {
                return Err(ResumeRefusal::Unverifiable);
            }
            let source_hash = hex_encode(&hasher.clone().finalize());
            assess_prefix(&record, partial_len, &partial_hash, &source_hash)?;
            (source, head, tail, Some(hasher))
        };

    let mut remote = match sftp
        .session()
        .open_with_flags(&hint.partial, OpenFlags::WRITE)
        .await
    {
        Ok(file) => file,
        Err(_) => {
            return Err(if sftp.session().metadata(&hint.partial).await.is_ok() {
                ResumeRefusal::Unsupported
            } else {
                ResumeRefusal::PartialDamaged
            });
        }
    };
    if remote
        .seek(SeekFrom::Start(record.confirmed_offset))
        .await
        .is_err()
    {
        return Err(ResumeRefusal::Unsupported);
    }
    let _ = &mut source;
    let mut ledger = Ledger::fresh(
        record.transfer,
        request,
        identity.clone(),
        hint.partial.clone(),
    );
    ledger.generation = record.generation;
    ledger.offset = record.confirmed_offset;
    ledger.hasher = prefix_hasher;
    ledger.head = head_hasher;
    ledger.tail = tail_window;
    ledger.record_path = PathBuf::from(&hint.record);
    ledger.partial = hint.partial.clone();
    ledger.confirmed = Some(record.clone());
    Ok(Prepared {
        source,
        destination: remote,
        written: record.confirmed_offset,
        ledger,
    })
}

async fn prepare_download(
    sftp: &mut TransferSftp,
    identity: &SourceIdentity,
    request: &TransferRequest,
) -> Result<Option<Prepared<russh_sftp::client::fs::File, tokio::fs::File>>, End> {
    let Some(hint) = &request.resume else {
        return Ok(None);
    };
    match open_download_resume(sftp, identity, request, hint).await {
        Ok(prepared) => Ok(Some(prepared)),
        Err(reason) => {
            if matches!(
                reason,
                ResumeRefusal::SourceChanged | ResumeRefusal::PartialDamaged
            ) {
                let _ = discard_local(Path::new(&hint.partial)).await;
                let _ = tokio::fs::remove_file(&hint.record).await;
            }
            Err(End::Failed(
                TransferFailure::ResumeRefused { reason },
                None,
                None,
            ))
        }
    }
}

async fn open_download_resume(
    sftp: &mut TransferSftp,
    identity: &SourceIdentity,
    request: &TransferRequest,
    hint: &ResumeHint,
) -> Result<Prepared<russh_sftp::client::fs::File, tokio::fs::File>, ResumeRefusal> {
    let record = load_matching_record(hint, request).await?;
    assess_identity(
        &record,
        identity.size,
        identity.modified_unix,
        identity.content_sha256.as_deref(),
    )?;
    let partial_path = PathBuf::from(&hint.partial);
    let partial_len = tokio::fs::metadata(&partial_path)
        .await
        .map_err(|_| ResumeRefusal::PartialDamaged)?
        .len();
    if partial_len < record.confirmed_offset || partial_len > record.source_size {
        return Err(ResumeRefusal::PartialDamaged);
    }

    let (remote, head_hasher, tail_window, prefix_hasher) =
        if let (Some(expected_head), Some(expected_tail)) =
            (record.head_sha256.as_deref(), record.tail_sha256.as_deref())
        {
            let local_anchors = read_local_anchors(&partial_path, record.confirmed_offset)
                .await
                .ok_or(ResumeRefusal::PartialDamaged)?;
            if local_anchors.head_sha256 != expected_head
                || local_anchors.tail_sha256 != expected_tail
            {
                return Err(ResumeRefusal::PartialDamaged);
            }
            let checked_by_ext = if let Some(ext) = sftp.extensions().await {
                verify_remote_via_check_file(
                    ext,
                    &request.source,
                    &record,
                    ResumeRefusal::SourceChanged,
                )
                .await?
            } else {
                false
            };
            if !checked_by_ext {
                let remote_anchors = if let Some(ext) = sftp.extensions().await {
                    ext.read_anchors(&request.source, record.confirmed_offset)
                        .await
                        .map_err(|_| ResumeRefusal::Unverifiable)?
                } else {
                    read_remote_anchors_fallback(
                        sftp.session(),
                        &request.source,
                        record.confirmed_offset,
                    )
                    .await
                    .ok_or(ResumeRefusal::Unverifiable)?
                };
                if remote_anchors.head_sha256 != expected_head
                    || remote_anchors.tail_sha256 != expected_tail
                {
                    return Err(ResumeRefusal::SourceChanged);
                }
            }
            let mut remote = sftp
                .session()
                .open(&request.source)
                .await
                .map_err(|_| ResumeRefusal::Unverifiable)?;
            if remote
                .seek(SeekFrom::Start(record.confirmed_offset))
                .await
                .is_err()
            {
                return Err(ResumeRefusal::Unsupported);
            }
            let head = HeadHasher::from_resumed(
                record.confirmed_offset,
                &local_anchors.head_bytes,
                expected_head.to_owned(),
            );
            let tail = TailWindow::from_bytes(&local_anchors.tail_bytes);
            (remote, head, tail, None)
        } else {
            let partial_hash = hash_local_prefix(&partial_path, record.confirmed_offset)
                .await
                .ok_or(ResumeRefusal::PartialDamaged)?;
            let mut remote = sftp
                .session()
                .open(&request.source)
                .await
                .map_err(|_| ResumeRefusal::Unverifiable)?;
            let mut hasher = Sha256::new();
            let mut head = HeadHasher::new();
            let mut tail = TailWindow::new();
            if !absorb_with_anchors(
                &mut remote,
                &mut hasher,
                &mut head,
                &mut tail,
                record.confirmed_offset,
            )
            .await
            {
                return Err(ResumeRefusal::Unverifiable);
            }
            let source_hash = hex_encode(&hasher.clone().finalize());
            assess_prefix(&record, partial_len, &partial_hash, &source_hash)?;
            (remote, head, tail, Some(hasher))
        };

    let mut destination = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(false)
        .truncate(false)
        .open(&partial_path)
        .await
        .map_err(|_| ResumeRefusal::Unsupported)?;
    if destination
        .seek(SeekFrom::Start(record.confirmed_offset))
        .await
        .is_err()
    {
        return Err(ResumeRefusal::Unsupported);
    }
    let mut ledger = Ledger::fresh(
        record.transfer,
        request,
        identity.clone(),
        hint.partial.clone(),
    );
    ledger.generation = record.generation;
    ledger.offset = record.confirmed_offset;
    ledger.hasher = prefix_hasher;
    ledger.head = head_hasher;
    ledger.tail = tail_window;
    ledger.record_path = PathBuf::from(&hint.record);
    ledger.confirmed = Some(record.clone());
    Ok(Prepared {
        source: remote,
        destination,
        written: record.confirmed_offset,
        ledger,
    })
}

async fn load_matching_record(
    hint: &ResumeHint,
    request: &TransferRequest,
) -> Result<PartialRecord, ResumeRefusal> {
    let record = read_record(Path::new(&hint.record)).await?;
    assess_hint(&record, hint, request)?;
    Ok(record)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn has_valid_anchors(record: &PartialRecord) -> bool {
    record.head_sha256.as_deref().is_some_and(is_sha256_hex)
        && record.tail_sha256.as_deref().is_some_and(is_sha256_hex)
}

fn assess_hint(
    record: &PartialRecord,
    hint: &ResumeHint,
    request: &TransferRequest,
) -> Result<(), ResumeRefusal> {
    let verifiable = has_valid_anchors(record) || is_sha256_hex(&record.prefix_sha256);
    if record.direction != request.direction
        || record.source != request.source
        || record.destination != request.destination
        || record.generation != hint.generation
        || record.confirmed_offset != hint.offset
        || !verifiable
        || hint.offset == 0
        || hint.partial.is_empty()
    {
        return Err(ResumeRefusal::Unverifiable);
    }
    if record.confirmed_offset > record.source_size {
        return Err(ResumeRefusal::PartialDamaged);
    }
    Ok(())
}

fn assess_identity(
    record: &PartialRecord,
    size: u64,
    modified_unix: Option<u64>,
    content_sha256: Option<&str>,
) -> Result<(), ResumeRefusal> {
    if size != record.source_size {
        return Err(ResumeRefusal::SourceChanged);
    }
    match record.source_modified_unix {
        Some(expected) => match modified_unix {
            Some(actual) if actual == expected => Ok(()),
            Some(_) => Err(ResumeRefusal::SourceChanged),
            None => Err(ResumeRefusal::Unverifiable),
        },
        None => match (record.content_sha256.as_deref(), content_sha256) {
            (Some(expected), Some(actual)) if expected == actual => Ok(()),
            (Some(_), Some(_)) => Err(ResumeRefusal::SourceChanged),
            _ => Err(ResumeRefusal::Unverifiable),
        },
    }
}

fn assess_prefix(
    record: &PartialRecord,
    partial_len: u64,
    partial_hash: &str,
    source_hash: &str,
) -> Result<(), ResumeRefusal> {
    if partial_len < record.confirmed_offset || partial_len > record.source_size {
        return Err(ResumeRefusal::PartialDamaged);
    }
    if partial_hash != record.prefix_sha256 {
        return Err(ResumeRefusal::PartialDamaged);
    }
    if source_hash != record.prefix_sha256 {
        return Err(ResumeRefusal::SourceChanged);
    }
    Ok(())
}

fn identity_matches(before: &SourceIdentity, after: &SourceIdentity) -> bool {
    before.size == after.size
        && before.modified_unix == after.modified_unix
        && before.content_sha256 == after.content_sha256
}

async fn local_identity(path: &Path) -> Option<SourceIdentity> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified_unix = metadata.modified().ok().and_then(unix_secs);
    let content_sha256 = if modified_unix.is_none() {
        Some(hash_local_all(path).await?)
    } else {
        None
    };
    Some(SourceIdentity {
        size: metadata.len(),
        modified_unix,
        content_sha256,
    })
}

async fn remote_identity(
    session: &SftpSession,
    path: &str,
) -> Result<SourceIdentity, TransferFailure> {
    let metadata = match session.metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) => return Err(failure_of(&error)),
    };
    if metadata.is_dir() {
        return Err(TransferFailure::Refused {
            reason: "the source is a directory, not a file".to_owned(),
        });
    }
    let Some(size) = metadata.size else {
        return Err(TransferFailure::Refused {
            reason: "the server did not report the source size".to_owned(),
        });
    };
    let modified_unix = metadata.mtime.map(u64::from);
    let content_sha256 = if modified_unix.is_none() {
        Some(
            hash_remote_all(session, path)
                .await
                .ok_or(TransferFailure::SourceUnreadable)?,
        )
    } else {
        None
    };
    Ok(SourceIdentity {
        size,
        modified_unix,
        content_sha256,
    })
}

async fn remote_len(session: &SftpSession, path: &str) -> Result<u64, ResumeRefusal> {
    let metadata = session
        .metadata(path)
        .await
        .map_err(|_| ResumeRefusal::PartialDamaged)?;
    metadata.size.ok_or(ResumeRefusal::PartialDamaged)
}

async fn read_local_anchors(path: &Path, confirmed_offset: u64) -> Option<AnchorProbe> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    read_seekable_anchors(&mut file, confirmed_offset).await
}

async fn read_remote_anchors_fallback(
    session: &SftpSession,
    path: &str,
    confirmed_offset: u64,
) -> Option<AnchorProbe> {
    let mut file = session.open(path).await.ok()?;
    read_seekable_anchors(&mut file, confirmed_offset).await
}

async fn read_seekable_anchors(
    reader: &mut (impl AsyncReadExt + AsyncSeekExt + Unpin),
    confirmed_offset: u64,
) -> Option<AnchorProbe> {
    let head_len = confirmed_offset.min(ANCHOR_LEN);
    let head_bytes = read_exact_len(reader, head_len).await?;
    let mut bytes_read = head_bytes.len() as u64;

    let tail_bytes = if confirmed_offset <= ANCHOR_LEN {
        head_bytes.clone()
    } else if confirmed_offset < ANCHOR_LEN * 2 {
        let extra_len = confirmed_offset - ANCHOR_LEN;
        let extra = read_exact_len(reader, extra_len).await?;
        bytes_read += extra.len() as u64;
        let keep_from = (confirmed_offset - ANCHOR_LEN) as usize;
        let mut tail = Vec::with_capacity(ANCHOR_LEN as usize);
        tail.extend_from_slice(&head_bytes[keep_from..]);
        tail.extend_from_slice(&extra);
        tail
    } else {
        let tail_start = confirmed_offset - ANCHOR_LEN;
        reader.seek(SeekFrom::Start(tail_start)).await.ok()?;
        let tail = read_exact_len(reader, ANCHOR_LEN).await?;
        bytes_read += tail.len() as u64;
        tail
    };

    Some(AnchorProbe {
        head_sha256: sha256_hex(&head_bytes),
        tail_sha256: sha256_hex(&tail_bytes),
        head_bytes,
        tail_bytes,
        bytes_read,
    })
}

async fn read_exact_len(reader: &mut (impl AsyncReadExt + Unpin), len: u64) -> Option<Vec<u8>> {
    let target = usize::try_from(len).ok()?;
    let mut out = vec![0u8; target];
    let mut filled = 0;
    while filled < target {
        let read = reader.read(&mut out[filled..]).await.ok()?;
        if read == 0 {
            return None;
        }
        filled += read;
    }
    Some(out)
}

async fn hash_remote_prefix(session: &SftpSession, path: &str, len: u64) -> Option<String> {
    let mut file = session.open(path).await.ok()?;
    let mut hasher = Sha256::new();
    if !absorb(&mut file, &mut hasher, len).await {
        return None;
    }
    Some(hex_encode(&hasher.finalize()))
}

async fn hash_remote_all(session: &SftpSession, path: &str) -> Option<String> {
    let mut file = session.open(path).await.ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = file.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hex_encode(&hasher.finalize()))
}

async fn hash_local_prefix(path: &Path, len: u64) -> Option<String> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut hasher = Sha256::new();
    if !absorb(&mut file, &mut hasher, len).await {
        return None;
    }
    Some(hex_encode(&hasher.finalize()))
}

async fn hash_local_all(path: &Path) -> Option<String> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = file.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hex_encode(&hasher.finalize()))
}

async fn absorb(reader: &mut (impl AsyncReadExt + Unpin), hasher: &mut Sha256, len: u64) -> bool {
    let mut left = len;
    let mut buffer = vec![0u8; CHUNK];
    while left > 0 {
        let want = usize::try_from(left.min(CHUNK as u64)).unwrap_or(CHUNK);
        let read = match reader.read(&mut buffer[..want]).await {
            Ok(read) => read,
            Err(_) => return false,
        };
        if read == 0 {
            return false;
        }
        hasher.update(&buffer[..read]);
        left -= read as u64;
    }
    true
}

async fn absorb_with_anchors(
    reader: &mut (impl AsyncReadExt + Unpin),
    hasher: &mut Sha256,
    head: &mut HeadHasher,
    tail: &mut TailWindow,
    len: u64,
) -> bool {
    let mut left = len;
    let mut buffer = vec![0u8; CHUNK];
    while left > 0 {
        let want = usize::try_from(left.min(CHUNK as u64)).unwrap_or(CHUNK);
        let read = match reader.read(&mut buffer[..want]).await {
            Ok(read) => read,
            Err(_) => return false,
        };
        if read == 0 {
            return false;
        }
        let chunk = &buffer[..read];
        hasher.update(chunk);
        head.note(chunk);
        tail.note(chunk);
        left -= read as u64;
    }
    true
}

fn resume_record_path(id: TransferId) -> PathBuf {
    std::env::temp_dir()
        .join("shellune-transfers")
        .join(format!("{id}.json"))
}

async fn write_record(path: &Path, record: &PartialRecord) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if tokio::fs::create_dir_all(parent).await.is_err() {
        return false;
    }
    let bytes = match serde_json::to_vec(record) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    let temporary = path.with_extension("tmp");
    if tokio::fs::write(&temporary, bytes).await.is_err() {
        return false;
    }
    tokio::fs::rename(&temporary, path).await.is_ok()
}

async fn read_record(path: &Path) -> Result<PartialRecord, ResumeRefusal> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| ResumeRefusal::Unverifiable)?;
    serde_json::from_slice(&bytes).map_err(|_| ResumeRefusal::Unverifiable)
}

/// Keeps a remote partial when its prefix was confirmed, and removes it otherwise.
async fn settle_remote(
    session: &SftpSession,
    ledger: &Ledger,
    partial: &str,
    keep: bool,
) -> (Option<String>, Option<ResumeHint>) {
    if keep && ledger.confirmed_offset() > 0 {
        if let Some(hint) = ledger.persist_confirmed().await {
            return (Some(partial.to_owned()), Some(hint));
        }
        return (Some(partial.to_owned()), None);
    }
    let residue = discard_remote(session, partial).await;
    let _ = tokio::fs::remove_file(&ledger.record_path).await;
    (residue, None)
}

/// Keeps a local partial when its prefix was confirmed, and removes it otherwise.
async fn settle_local(
    ledger: &Ledger,
    partial: &Path,
    keep: bool,
) -> (Option<String>, Option<ResumeHint>) {
    if keep && ledger.confirmed_offset() > 0 {
        if let Some(hint) = ledger.persist_confirmed().await {
            return (Some(partial.display().to_string()), Some(hint));
        }
        return (Some(partial.display().to_string()), None);
    }
    let residue = discard_local(partial).await;
    let _ = tokio::fs::remove_file(&ledger.record_path).await;
    (residue, None)
}

fn unix_secs(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

impl Clone for SourceIdentity {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            modified_unix: self.modified_unix,
            content_sha256: self.content_sha256.clone(),
        }
    }
}

/// The temporary name a target's content is written under, in its own directory.
///
/// The path is shellune-core's answer ([shellune_core::partial_path]), not a second
/// opinion: the window derives the leftover of a task whose worker died from the same
/// rule, and two derivations that disagree would name two different files.
fn remote_partial(target: &str, id: TransferId) -> String {
    shellune_core::partial_path(TransferDirection::Upload, target, id)
}

/// The temporary name a local target is written under, beside the target.
fn local_partial(target: &Path, id: TransferId) -> PathBuf {
    PathBuf::from(shellune_core::partial_path(
        TransferDirection::Download,
        &target.to_string_lossy(),
        id,
    ))
}

/// Removes a partial remote file, naming it when it could not be removed.
async fn discard_remote(session: &SftpSession, path: &str) -> Option<String> {
    match session.remove_file(path).await {
        Ok(()) => None,
        Err(_) => Some(path.to_owned()),
    }
}

/// Removes a partial local file, naming it when it could not be removed.
async fn discard_local(path: &Path) -> Option<String> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => None,
        Err(_) => Some(path.display().to_string()),
    }
}

/// The failure a write error describes, asking the server when the code is generic.
///
/// OpenSSH answers a write onto a full disk with the same generic `Failure` it uses for
/// many refusals, so the error text alone cannot tell the user what to do. The server can
/// be asked how much room is left in the directory being written (the
/// `statvfs@openssh.com` extension); an answer of "nothing" is what makes this report a
/// full disk instead of a lost connection.
async fn write_failure(
    session: &SftpSession,
    directory: &str,
    error: &std::io::Error,
) -> TransferFailure {
    if is_out_of_space(&error.to_string()) {
        return TransferFailure::NoSpace;
    }
    if server_is_full(session, directory).await {
        return TransferFailure::NoSpace;
    }
    io_failure(error)
}

/// Whether the server reports that the file system holding a path has no room left.
async fn server_is_full(session: &SftpSession, directory: &str) -> bool {
    match session.fs_info(directory).await {
        Ok(Some(info)) => info.blocks_avail == 0 || info.blocks_free == 0,
        _ => false,
    }
}

/// Whether a server message describes a full disk or an exhausted quota.
fn is_out_of_space(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("no space") || message.contains("quota") || message.contains("disk full")
}

/// The failure one SFTP answer describes.
fn failure_of(error: &SftpError) -> TransferFailure {
    match error {
        SftpError::Status(status) => {
            if is_out_of_space(&status.error_message) {
                return TransferFailure::NoSpace;
            }
            match status.status_code {
                StatusCode::NoSuchFile => TransferFailure::NotFound,
                StatusCode::PermissionDenied => TransferFailure::PermissionDenied,
                StatusCode::NoConnection | StatusCode::ConnectionLost => {
                    TransferFailure::ConnectionLost
                }
                other => TransferFailure::Refused {
                    reason: format!("{} ({other})", status.error_message),
                },
            }
        }
        // A request that was never answered is a connection that is no longer usable;
        // the channel is opened again by the next transfer, which is why this does not
        // close anything else.
        SftpError::Timeout => TransferFailure::ConnectionLost,
        SftpError::IO(reason) | SftpError::Limited(reason) => {
            if is_out_of_space(reason) {
                TransferFailure::NoSpace
            } else {
                TransferFailure::ConnectionLost
            }
        }
        other => TransferFailure::Refused {
            reason: other.to_string(),
        },
    }
}

/// The failure one stream error describes.
fn io_failure(error: &std::io::Error) -> TransferFailure {
    if is_out_of_space(&error.to_string()) {
        TransferFailure::NoSpace
    } else {
        TransferFailure::ConnectionLost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_name_sits_beside_its_target_and_names_itself() {
        let id = TransferId::new();
        assert_eq!(
            remote_partial("/home/deploy/report.txt", id),
            format!("/home/deploy/{PARTIAL_PREFIX}{id}")
        );
        assert_eq!(
            remote_partial("/report.txt", id),
            format!("/{PARTIAL_PREFIX}{id}")
        );

        let local = local_partial(Path::new("C:/work/report.txt"), id);
        assert_eq!(
            local,
            Path::new("C:/work").join(format!("{PARTIAL_PREFIX}{id}"))
        );
        assert!(
            !local.to_string_lossy().contains("report"),
            "the temporary file must not be mistaken for the target"
        );
    }

    #[test]
    fn a_chinese_name_with_spaces_keeps_its_exact_characters() {
        let id = TransferId::new();
        let target = "/home/deploy/文档 与 空格/报告 终稿.txt";
        let partial = remote_partial(target, id);
        assert!(partial.starts_with("/home/deploy/文档 与 空格/"));
        assert!(partial.ends_with(&format!("{PARTIAL_PREFIX}{id}")));
    }

    #[test]
    fn a_full_disk_is_told_apart_from_other_refusals() {
        let status = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::Failure,
            error_message: "Failure: No space left on device".to_owned(),
            language_tag: String::new(),
        };
        assert_eq!(
            failure_of(&SftpError::Status(status)),
            TransferFailure::NoSpace
        );

        let refused = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::PermissionDenied,
            error_message: "Permission denied".to_owned(),
            language_tag: String::new(),
        };
        assert_eq!(
            failure_of(&SftpError::Status(refused)),
            TransferFailure::PermissionDenied
        );

        let missing = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::NoSuchFile,
            error_message: "No such file".to_owned(),
            language_tag: String::new(),
        };
        assert_eq!(
            failure_of(&SftpError::Status(missing)),
            TransferFailure::NotFound
        );
    }

    #[test]
    fn a_link_stops_accepting_commands_once_it_is_closed() {
        let (commands, _receiver) = unbounded_channel();
        let (_events, events) = unbounded_channel();
        let mut link = TransferLink::new(commands, events);
        assert!(link.send(TransferCommand::Start(TransferRequest {
            transfer: TransferId::new(),
            direction: TransferDirection::Upload,
            source: "a.txt".to_owned(),
            destination: "/home/deploy/a.txt".to_owned(),
            resume: None,
            protocol: TransferProtocol::Sftp,
            recursive: false,
        })));
        link.close();
        assert!(link.is_closed());
        assert!(
            !link.send(TransferCommand::Cancel {
                transfer: TransferId::new()
            }),
            "a closed link must not promise to serve a command"
        );
        assert!(link.drain().is_empty());
        assert!(
            link.events_open(),
            "closing commands does not drop a queued report"
        );
    }

    #[test]
    fn a_queued_report_is_read_after_the_worker_is_gone() {
        let (commands, _receiver) = unbounded_channel();
        let (events, incoming) = unbounded_channel();
        let mut link = TransferLink::new(commands, incoming);
        let id = TransferId::new();
        events
            .send(TransferEvent {
                transfer: id,
                update: TransferUpdate::Checkpoint(ResumeHint {
                    partial: "/home/deploy/.shellune-part-kept".to_owned(),
                    record: "kept.json".to_owned(),
                    offset: 4096,
                    generation: 1,
                }),
            })
            .expect("the report is queued");
        drop(events);
        let drained = link.drain();
        assert_eq!(drained.len(), 1, "the queued report is not discarded");
        assert!(matches!(
            drained[0].update,
            TransferUpdate::Checkpoint(ref hint) if hint.offset == 4096
        ));
        assert!(!link.events_open(), "the worker is gone after that report");
        assert!(link.drain().is_empty());
    }

    #[test]
    fn a_request_is_built_from_the_task_it_belongs_to() {
        let task = Transfer::queued(
            shellune_core::SessionId::new(),
            TransferDirection::Download,
            "/home/deploy/说明 文档.txt",
            "C:/work/说明 文档.txt",
        );
        let request = TransferRequest::for_transfer(&task);
        assert_eq!(request.transfer, task.id());
        assert_eq!(request.direction, TransferDirection::Download);
        assert_eq!(request.source, "/home/deploy/说明 文档.txt");
        assert_eq!(request.destination, "C:/work/说明 文档.txt");
        assert!(request.resume.is_none());
    }

    fn record(offset: u64, size: u64) -> PartialRecord {
        PartialRecord {
            transfer: TransferId::new(),
            direction: TransferDirection::Upload,
            source: "C:/work/report.txt".to_owned(),
            destination: "/home/deploy/report.txt".to_owned(),
            source_size: size,
            source_modified_unix: Some(10),
            content_sha256: None,
            prefix_sha256: "ab".repeat(32),
            head_sha256: None,
            tail_sha256: None,
            confirmed_offset: offset,
            generation: 1,
        }
    }

    fn hint_for(record: &PartialRecord) -> ResumeHint {
        ResumeHint {
            partial: "/home/deploy/.shellune-part-x".to_owned(),
            record: "C:/temp/x.json".to_owned(),
            offset: record.confirmed_offset,
            generation: record.generation,
        }
    }

    fn request_for(record: &PartialRecord) -> TransferRequest {
        TransferRequest {
            transfer: TransferId::new(),
            direction: record.direction,
            source: record.source.clone(),
            destination: record.destination.clone(),
            resume: Some(hint_for(record)),
            protocol: TransferProtocol::Sftp,
            recursive: false,
        }
    }

    #[test]
    fn a_checkpoint_rejects_a_source_that_changed_and_a_prefix_that_does_not_match() {
        let record = record(4, 8);
        let request = request_for(&record);
        let hint = hint_for(&record);
        assert_eq!(assess_hint(&record, &hint, &request), Ok(()));
        assert_eq!(
            assess_identity(&record, 8, Some(10), None),
            Ok(()),
            "the same size and mtime still describe this source"
        );
        assert_eq!(
            assess_identity(&record, 9, Some(10), None),
            Err(ResumeRefusal::SourceChanged)
        );
        assert_eq!(
            assess_identity(&record, 8, Some(11), None),
            Err(ResumeRefusal::SourceChanged)
        );
        assert_eq!(
            assess_identity(&record, 8, None, None),
            Err(ResumeRefusal::Unverifiable),
            "a recorded mtime that can no longer be read is not a resume"
        );
        let hash = record.prefix_sha256.clone();
        assert_eq!(assess_prefix(&record, 4, &hash, &hash), Ok(()));
        assert_eq!(
            assess_prefix(&record, 3, &hash, &hash),
            Err(ResumeRefusal::PartialDamaged),
            "a short partial file is damaged"
        );
        assert_eq!(
            assess_prefix(&record, 4, "ff", &hash),
            Err(ResumeRefusal::PartialDamaged)
        );
        assert_eq!(
            assess_prefix(&record, 4, &hash, "ee"),
            Err(ResumeRefusal::SourceChanged),
            "a prefix that is not the source's prefix is not resumed"
        );
    }

    #[test]
    fn a_checkpoint_without_a_time_needs_the_content_hash() {
        let mut record = record(4, 8);
        record.source_modified_unix = None;
        record.content_sha256 = Some("cd".repeat(32));
        assert_eq!(
            assess_identity(&record, 8, None, Some(&"cd".repeat(32))),
            Ok(())
        );
        assert_eq!(
            assess_identity(&record, 8, None, Some(&"00".repeat(32))),
            Err(ResumeRefusal::SourceChanged)
        );
        assert_eq!(
            assess_identity(&record, 8, None, None),
            Err(ResumeRefusal::Unverifiable)
        );
    }

    #[test]
    fn head_hasher_and_tail_window_match_slices_across_boundaries() {
        let total_len = (ANCHOR_LEN as usize) * 3 + 1234;
        let data: Vec<u8> = (0..total_len).map(|i| ((i * 31) % 251) as u8).collect();
        let mut head = HeadHasher::new();
        let mut tail = TailWindow::new();
        for chunk in data.chunks(17_000) {
            head.note(chunk);
            tail.note(chunk);
        }
        assert_eq!(head.hash(), sha256_hex(&data[..ANCHOR_LEN as usize]));
        assert_eq!(
            tail.hash(),
            sha256_hex(&data[total_len - ANCHOR_LEN as usize..])
        );

        // Resumed ledger at offset < ANCHOR_LEN continues hashing up to ANCHOR_LEN.
        let split = 10_000usize;
        let mut resumed_head =
            HeadHasher::from_resumed(split as u64, &data[..split], sha256_hex(&data[..split]));
        let mut resumed_tail = TailWindow::from_bytes(&data[..split]);
        for chunk in data[split..].chunks(23_000) {
            resumed_head.note(chunk);
            resumed_tail.note(chunk);
        }
        assert_eq!(resumed_head.hash(), head.hash());
        assert_eq!(resumed_tail.hash(), tail.hash());
    }

    #[test]
    fn assess_hint_accepts_anchor_only_records_after_bounded_resume() {
        let mut rec = record(256 * 1024, 1024 * 1024);
        rec.prefix_sha256 = String::new();
        rec.head_sha256 = Some("11".repeat(32));
        rec.tail_sha256 = Some("22".repeat(32));
        let request = request_for(&rec);
        let hint = hint_for(&rec);
        assert_eq!(assess_hint(&rec, &hint, &request), Ok(()));

        rec.tail_sha256 = None;
        assert_eq!(
            assess_hint(&rec, &hint, &request),
            Err(ResumeRefusal::Unverifiable)
        );
    }

    /// Minimal in-memory SFTP v3 server for testing `SftpExtensions` wire encoding,
    /// `posix-rename@openssh.com`, `check-file-name`, and exact bounded anchor reads.
    async fn run_mock_sftp_server(
        mut stream: tokio::io::DuplexStream,
        extensions: Vec<(String, String)>,
        files: std::sync::Arc<tokio::sync::Mutex<HashMap<String, Vec<u8>>>>,
        read_bytes_counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
        posix_rename_calls: std::sync::Arc<tokio::sync::Mutex<Vec<(String, String)>>>,
        fail_posix_rename: bool,
    ) {
        use std::sync::atomic::Ordering;

        fn read_u32(slice: &[u8], pos: &mut usize) -> Option<u32> {
            let bytes = slice.get(*pos..*pos + 4)?;
            *pos += 4;
            Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        fn read_u64(slice: &[u8], pos: &mut usize) -> Option<u64> {
            let bytes = slice.get(*pos..*pos + 8)?;
            *pos += 8;
            Some(u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]))
        }
        fn read_str(slice: &[u8], pos: &mut usize) -> Option<String> {
            let len = read_u32(slice, pos)? as usize;
            let bytes = slice.get(*pos..*pos + len)?;
            *pos += len;
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
        async fn send_packet(stream: &mut tokio::io::DuplexStream, kind: u8, body: &[u8]) {
            let len = (1 + body.len()) as u32;
            let mut frame = Vec::with_capacity(4 + 1 + body.len());
            frame.extend_from_slice(&len.to_be_bytes());
            frame.push(kind);
            frame.extend_from_slice(body);
            let _ = stream.write_all(&frame).await;
            let _ = stream.flush().await;
        }
        async fn send_status(stream: &mut tokio::io::DuplexStream, id: u32, code: u32, msg: &str) {
            let mut body = Vec::new();
            body.extend_from_slice(&id.to_be_bytes());
            body.extend_from_slice(&code.to_be_bytes());
            encode_sftp_string(&mut body, msg);
            encode_sftp_string(&mut body, "");
            send_packet(stream, 101, &body).await; // SSH_FXP_STATUS
        }

        let mut handles: HashMap<String, String> = HashMap::new();
        let mut next_handle = 1u32;

        loop {
            let mut len_buf = [0u8; 4];
            if stream.read_exact(&mut len_buf).await.is_err() {
                break;
            }
            let pkt_len = u32::from_be_bytes(len_buf) as usize;
            let mut pkt = vec![0u8; pkt_len];
            if stream.read_exact(&mut pkt).await.is_err() {
                break;
            }
            let kind = pkt[0];
            let payload = &pkt[1..];
            let mut pos = 0usize;
            match kind {
                1 => {
                    // SSH_FXP_INIT -> SSH_FXP_VERSION (2)
                    let mut body = Vec::new();
                    body.extend_from_slice(&3u32.to_be_bytes());
                    for (k, v) in &extensions {
                        encode_sftp_string(&mut body, k);
                        encode_sftp_string(&mut body, v);
                    }
                    send_packet(&mut stream, 2, &body).await;
                }
                3 => {
                    // SSH_FXP_OPEN -> SSH_FXP_HANDLE (102)
                    let id = read_u32(payload, &mut pos).unwrap();
                    let path = read_str(payload, &mut pos).unwrap();
                    if files.lock().await.contains_key(&path) {
                        let handle = format!("h{next_handle}");
                        next_handle += 1;
                        handles.insert(handle.clone(), path);
                        let mut body = Vec::new();
                        body.extend_from_slice(&id.to_be_bytes());
                        encode_sftp_string(&mut body, &handle);
                        send_packet(&mut stream, 102, &body).await;
                    } else {
                        send_status(&mut stream, id, 2, "No such file").await;
                    }
                }
                4 => {
                    // SSH_FXP_CLOSE
                    let id = read_u32(payload, &mut pos).unwrap();
                    let handle = read_str(payload, &mut pos).unwrap();
                    handles.remove(&handle);
                    send_status(&mut stream, id, 0, "OK").await;
                }
                5 => {
                    // SSH_FXP_READ -> SSH_FXP_DATA (103)
                    let id = read_u32(payload, &mut pos).unwrap();
                    let handle = read_str(payload, &mut pos).unwrap();
                    let offset = read_u64(payload, &mut pos).unwrap() as usize;
                    let len = read_u32(payload, &mut pos).unwrap() as usize;
                    if let Some(path) = handles.get(&handle) {
                        let map = files.lock().await;
                        if let Some(content) = map.get(path) {
                            if offset >= content.len() {
                                send_status(&mut stream, id, 1, "EOF").await;
                            } else {
                                let end = (offset + len).min(content.len());
                                let slice = &content[offset..end];
                                read_bytes_counter.fetch_add(slice.len() as u64, Ordering::SeqCst);
                                let mut body = Vec::with_capacity(8 + slice.len());
                                body.extend_from_slice(&id.to_be_bytes());
                                body.extend_from_slice(&(slice.len() as u32).to_be_bytes());
                                body.extend_from_slice(slice);
                                send_packet(&mut stream, 103, &body).await;
                            }
                        } else {
                            send_status(&mut stream, id, 2, "No such file").await;
                        }
                    } else {
                        send_status(&mut stream, id, 4, "Invalid handle").await;
                    }
                }
                200 => {
                    // SSH_FXP_EXTENDED
                    let id = read_u32(payload, &mut pos).unwrap();
                    let req = read_str(payload, &mut pos).unwrap();
                    if req == EXT_POSIX_RENAME {
                        let oldpath = read_str(payload, &mut pos).unwrap();
                        let newpath = read_str(payload, &mut pos).unwrap();
                        posix_rename_calls
                            .lock()
                            .await
                            .push((oldpath.clone(), newpath.clone()));
                        if fail_posix_rename {
                            send_status(&mut stream, id, 3, "Permission denied").await;
                        } else {
                            let mut map = files.lock().await;
                            if let Some(bytes) = map.remove(&oldpath) {
                                map.insert(newpath, bytes);
                                send_status(&mut stream, id, 0, "OK").await;
                            } else {
                                send_status(&mut stream, id, 2, "No such file").await;
                            }
                        }
                    } else if req == EXT_CHECK_FILE_NAME {
                        let path = read_str(payload, &mut pos).unwrap();
                        let _algs = read_str(payload, &mut pos).unwrap();
                        let start = read_u64(payload, &mut pos).unwrap() as usize;
                        let length = read_u64(payload, &mut pos).unwrap() as usize;
                        let _block = read_u32(payload, &mut pos).unwrap();
                        let map = files.lock().await;
                        if let Some(content) = map.get(&path) {
                            let end = if length == 0 {
                                content.len()
                            } else {
                                (start + length).min(content.len())
                            };
                            let mut hasher = Sha256::new();
                            hasher.update(&content[start..end]);
                            let digest = hasher.finalize();
                            let mut body = Vec::new();
                            body.extend_from_slice(&id.to_be_bytes());
                            encode_sftp_string(&mut body, "sha256");
                            body.extend_from_slice(&digest);
                            send_packet(&mut stream, 201, &body).await; // SSH_FXP_EXTENDED_REPLY
                        } else {
                            send_status(&mut stream, id, 2, "No such file").await;
                        }
                    } else {
                        send_status(&mut stream, id, 8, "Unsupported").await;
                    }
                }
                _ => {
                    let id = read_u32(payload, &mut pos).unwrap_or(0);
                    send_status(&mut stream, id, 8, "Unsupported").await;
                }
            }
        }
    }

    #[tokio::test]
    async fn sftp_extensions_atomic_posix_rename_and_bounded_anchor_reads() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};

        let file_size = 2 * 1024 * 1024;
        let confirmed_offset = (1536 * 1024) as u64; // 1.5 MiB
        let payload: Vec<u8> = (0..file_size).map(|i| ((i * 17) % 251) as u8).collect();

        let files = Arc::new(tokio::sync::Mutex::new(HashMap::from([
            ("/srv/target.bin".to_owned(), b"old-content".to_vec()),
            ("/srv/.shellune-part-1".to_owned(), payload.clone()),
        ])));
        let read_bytes = Arc::new(AtomicU64::new(0));
        let renames = Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(run_mock_sftp_server(
            server_io,
            vec![(EXT_POSIX_RENAME.to_owned(), "1".to_owned())],
            files.clone(),
            read_bytes.clone(),
            renames.clone(),
            false,
        ));

        let ext = SftpExtensions::new(client_io, 5)
            .await
            .expect("extensions init");
        assert!(ext.supports_posix_rename());
        assert!(!ext.supports_check_file_sha256());

        // Bounded anchor probe on a 1.5 MiB checkpoint reads EXACTLY 128 KiB over the wire.
        let probe = ext
            .read_anchors("/srv/.shellune-part-1", confirmed_offset)
            .await
            .expect("anchor probe succeeds");
        assert_eq!(probe.bytes_read, ANCHOR_LEN * 2);
        assert_eq!(read_bytes.load(Ordering::SeqCst), ANCHOR_LEN * 2);
        assert!(
            read_bytes.load(Ordering::SeqCst) <= 128 * 1024,
            "bounded anchor check must read at most 128 KiB, far less than 1.5 MiB prefix"
        );
        assert_eq!(
            probe.head_sha256,
            sha256_hex(&payload[..ANCHOR_LEN as usize])
        );
        assert_eq!(
            probe.tail_sha256,
            sha256_hex(
                &payload[(confirmed_offset - ANCHOR_LEN) as usize..confirmed_offset as usize]
            )
        );

        // Atomic posix-rename@openssh.com replaces existing target directly.
        ext.posix_rename("/srv/.shellune-part-1", "/srv/target.bin")
            .await
            .expect("posix-rename succeeds");
        assert_eq!(
            renames.lock().await.as_slice(),
            &[(
                "/srv/.shellune-part-1".to_owned(),
                "/srv/target.bin".to_owned()
            )]
        );
        assert_eq!(
            files.lock().await.get("/srv/target.bin").map(Vec::len),
            Some(file_size)
        );
        assert!(!files.lock().await.contains_key("/srv/.shellune-part-1"));

        ext.close();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn sftp_extensions_check_file_name_verifies_with_zero_data_bytes() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};

        let confirmed_offset = (1536 * 1024) as u64; // 1.5 MiB
        let payload: Vec<u8> = (0..2 * 1024 * 1024)
            .map(|i| ((i * 29) % 251) as u8)
            .collect();
        let expected_prefix = sha256_hex(&payload[..confirmed_offset as usize]);

        let files = Arc::new(tokio::sync::Mutex::new(HashMap::from([(
            "/srv/big.bin".to_owned(),
            payload,
        )])));
        let read_bytes = Arc::new(AtomicU64::new(0));
        let renames = Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(run_mock_sftp_server(
            server_io,
            vec![(EXT_CHECK_FILE.to_owned(), "md5,sha1,sha256".to_owned())],
            files,
            read_bytes.clone(),
            renames,
            false,
        ));

        let ext = SftpExtensions::new(client_io, 5)
            .await
            .expect("extensions init");
        assert!(!ext.supports_posix_rename());
        assert!(ext.supports_check_file_sha256());

        let mut rec = record(confirmed_offset, 2 * 1024 * 1024);
        rec.prefix_sha256 = expected_prefix;
        let verified =
            verify_remote_via_check_file(&ext, "/srv/big.bin", &rec, ResumeRefusal::PartialDamaged)
                .await
                .expect("server hash matches");
        assert!(verified);
        assert_eq!(
            read_bytes.load(Ordering::SeqCst),
            0,
            "server-side check-file-name reads zero file data bytes over the wire"
        );

        // Tampered expected digest is rejected explicitly.
        rec.prefix_sha256 = "00".repeat(32);
        let refused =
            verify_remote_via_check_file(&ext, "/srv/big.bin", &rec, ResumeRefusal::PartialDamaged)
                .await;
        assert_eq!(refused, Err(ResumeRefusal::PartialDamaged));

        ext.close();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn sftp_extensions_failed_posix_rename_preserves_existing_target() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicU64;

        let files = Arc::new(tokio::sync::Mutex::new(HashMap::from([
            ("/srv/target.bin".to_owned(), b"original".to_vec()),
            ("/srv/.shellune-part-1".to_owned(), b"replacement".to_vec()),
        ])));
        let read_bytes = Arc::new(AtomicU64::new(0));
        let renames = Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(run_mock_sftp_server(
            server_io,
            vec![(EXT_POSIX_RENAME.to_owned(), "1".to_owned())],
            files.clone(),
            read_bytes,
            renames,
            true,
        ));

        let ext = SftpExtensions::new(client_io, 5)
            .await
            .expect("extensions init");
        assert!(
            ext.posix_rename("/srv/.shellune-part-1", "/srv/target.bin")
                .await
                .is_err()
        );
        assert_eq!(
            files.lock().await.get("/srv/target.bin").map(Vec::as_slice),
            Some(b"original".as_slice()),
            "a failed atomic replace must leave the existing target intact"
        );

        ext.close();
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn check_file_name_transport_failure_returns_unverifiable_and_missing_returns_mismatch() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicU64;

        let files = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let read_bytes = Arc::new(AtomicU64::new(0));
        let renames = Arc::new(tokio::sync::Mutex::new(Vec::new()));

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(run_mock_sftp_server(
            server_io,
            vec![(EXT_CHECK_FILE.to_owned(), "sha256".to_owned())],
            files,
            read_bytes,
            renames,
            false,
        ));

        let ext = SftpExtensions::new(client_io, 1)
            .await
            .expect("extensions init");
        let rec = record(64 * 1024, 128 * 1024);

        // Missing file on server maps to the caller's mismatch refusal (PartialDamaged).
        let missing = verify_remote_via_check_file(
            &ext,
            "/srv/missing.bin",
            &rec,
            ResumeRefusal::PartialDamaged,
        )
        .await;
        assert_eq!(missing, Err(ResumeRefusal::PartialDamaged));

        // Dropping the mock server produces a transport error, which must map to
        // Unverifiable (not PartialDamaged/SourceChanged) so intact partials stay intact.
        server_task.abort();
        let _ = server_task.await;
        let dropped = verify_remote_via_check_file(
            &ext,
            "/srv/intact.bin",
            &rec,
            ResumeRefusal::PartialDamaged,
        )
        .await;
        assert_eq!(
            dropped,
            Err(ResumeRefusal::Unverifiable),
            "transient transport errors must not mark an intact partial as damaged"
        );

        ext.close();
    }

    #[tokio::test]
    async fn pause_without_persisted_hint_resets_ledger_and_sha256_state() {
        let sftp_bin = [
            "/usr/lib/openssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
            "/usr/libexec/sftp-server",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).exists());
        let Some(sftp_bin) = sftp_bin else {
            return;
        };

        let work_dir = std::env::temp_dir().join(format!(
            "shellune-transfer-hint-none-reset-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&work_dir);
        std::fs::create_dir_all(&work_dir).unwrap();

        // Pace the in-process sftp-server pipe so PROGRESS_INTERVAL (80ms) fires reliably
        // mid-stream before EOF even on fast Linux runners with opt-level=2 dependencies.
        const PACE_BYTES: usize = 256 * 1024;
        const PACE_DELAY: Duration = Duration::from_millis(12);

        struct PacedIo<S> {
            inner: S,
            read_budget: usize,
            write_budget: usize,
            read_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
            write_sleep: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
        }

        impl<S> PacedIo<S> {
            fn new(inner: S) -> Self {
                Self {
                    inner,
                    read_budget: PACE_BYTES,
                    write_budget: PACE_BYTES,
                    read_sleep: None,
                    write_sleep: None,
                }
            }
        }

        impl<S: AsyncRead + Unpin> AsyncRead for PacedIo<S> {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
                buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                let this = self.get_mut();
                if let Some(sleep) = this.read_sleep.as_mut() {
                    if sleep.as_mut().poll(cx).is_pending() {
                        return std::task::Poll::Pending;
                    }
                    this.read_sleep = None;
                    this.read_budget = PACE_BYTES;
                }
                let before = buf.filled().len();
                let poll = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
                if let std::task::Poll::Ready(Ok(())) = &poll {
                    let read = buf.filled().len().saturating_sub(before);
                    if read > 0 {
                        this.read_budget = this.read_budget.saturating_sub(read);
                        if this.read_budget == 0 {
                            this.read_sleep = Some(Box::pin(tokio::time::sleep(PACE_DELAY)));
                        }
                    }
                }
                poll
            }
        }

        impl<S: AsyncWrite + Unpin> AsyncWrite for PacedIo<S> {
            fn poll_write(
                self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
                buf: &[u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                let this = self.get_mut();
                if let Some(sleep) = this.write_sleep.as_mut() {
                    if sleep.as_mut().poll(cx).is_pending() {
                        return std::task::Poll::Pending;
                    }
                    this.write_sleep = None;
                    this.write_budget = PACE_BYTES;
                }
                let poll = std::pin::Pin::new(&mut this.inner).poll_write(cx, buf);
                if let std::task::Poll::Ready(Ok(written)) = &poll
                    && *written > 0
                {
                    this.write_budget = this.write_budget.saturating_sub(*written);
                    if this.write_budget == 0 {
                        this.write_sleep = Some(Box::pin(tokio::time::sleep(PACE_DELAY)));
                    }
                }
                poll
            }

            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
            }

            fn poll_shutdown(
                self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
            }
        }

        // 4 MiB deterministic payload (> 2 * ANCHOR_LEN) paced over PacedIo so both
        // pauses reliably happen mid-stream before EOF.
        let payload: Vec<u8> = (0..(4 * 1024 * 1024))
            .map(|i| ((i * 29 + 11) % 251) as u8)
            .collect();

        for direction in [TransferDirection::Upload, TransferDirection::Download] {
            let mut child = tokio::process::Command::new(sftp_bin)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn sftp-server");
            let stdin = child.stdin.take().unwrap();
            let stdout = child.stdout.take().unwrap();
            let session = SftpSession::new_with_config(
                PacedIo::new(tokio::io::join(stdout, stdin)),
                Config {
                    request_timeout_secs: REQUEST_TIMEOUT_SECS,
                    ..Config::default()
                },
            )
            .await
            .expect("init sftp session");
            let (commands_tx, _commands_rx) = unbounded_channel();
            let mut sftp = TransferSftp {
                session,
                commands: commands_tx,
                extensions: None,
                extensions_probed: true,
            };

            let tag = match direction {
                TransferDirection::Upload => "upload",
                TransferDirection::Download => "download",
            };
            let src = work_dir.join(format!("{tag}-src.bin"));
            let dst = work_dir.join(format!("{tag}-dst.bin"));
            std::fs::write(&src, &payload).unwrap();

            let id = TransferId::new();
            let record_path = resume_record_path(id);
            let record_tmp = record_path.with_extension("tmp");
            let _ = std::fs::remove_file(&record_path);
            let _ = std::fs::remove_dir_all(&record_path);
            let _ = std::fs::remove_file(&record_tmp);
            // Block write_record() with a directory at record_path so the first
            // mid-transfer Pause has written > 0 (dirty Ledger) yet hint == None.
            std::fs::create_dir_all(&record_path).unwrap();

            let request = TransferRequest {
                transfer: id,
                direction,
                source: src.to_string_lossy().into_owned(),
                destination: dst.to_string_lossy().into_owned(),
                resume: None,
                protocol: TransferProtocol::Sftp,
                recursive: false,
            };
            let (events_tx, mut events_rx) = unbounded_channel();
            let (msg_tx, msg_rx) = unbounded_channel();

            let transfer_task = tokio::spawn(async move {
                let mut job = Job {
                    id,
                    events: events_tx,
                    messages: msg_rx,
                };
                let end = match direction {
                    TransferDirection::Upload => {
                        upload_file(&mut sftp, &src, &request, &mut job).await
                    }
                    TransferDirection::Download => {
                        download_file(&mut sftp, &request, &mut job).await
                    }
                };
                sftp.close().await;
                end
            });

            // 1. Wait until bytes are written (dirty Ledger), then pause while record_path is blocked.
            let mut sent_first_pause = false;
            let first_paused = tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(event) = events_rx.recv().await {
                    match event.update {
                        TransferUpdate::Progress { transferred, .. }
                            if transferred > 0 && !sent_first_pause =>
                        {
                            sent_first_pause = true;
                            msg_tx.send(TaskMessage::Pause).unwrap();
                        }
                        TransferUpdate::Paused {
                            transferred,
                            resume,
                            ..
                        } => return (transferred, resume),
                        TransferUpdate::Started | TransferUpdate::Progress { .. } => {}
                        other => panic!("{tag}: unexpected update before first pause: {other:?}"),
                    }
                }
                panic!("{tag}: transfer ended before first pause");
            })
            .await
            .expect("first pause timed out");
            assert_eq!(
                first_paused,
                (0, None),
                "{tag}: Paused without persisted ResumeHint must report transferred=0 and resume=None"
            );

            // 2. Unblock record_path, resume from offset 0, and pause a second time after
            //    progress to verify Ledger offset and SHA-256 anchors are completely clean.
            std::fs::remove_dir_all(&record_path).unwrap();
            let _ = std::fs::remove_file(&record_tmp);
            msg_tx.send(TaskMessage::Resume).unwrap();

            let mut saw_first_resumed = false;
            let mut sent_second_pause = false;
            let second_paused = tokio::time::timeout(Duration::from_secs(20), async {
                while let Some(event) = events_rx.recv().await {
                    match event.update {
                        TransferUpdate::Resumed => saw_first_resumed = true,
                        TransferUpdate::Progress { transferred, .. }
                            if saw_first_resumed && transferred > 0 && !sent_second_pause =>
                        {
                            sent_second_pause = true;
                            msg_tx.send(TaskMessage::Pause).unwrap();
                        }
                        TransferUpdate::Paused {
                            transferred,
                            resume,
                            ..
                        } => return (transferred, resume),
                        TransferUpdate::Checkpoint { .. } | TransferUpdate::Progress { .. } => {}
                        other => panic!("{tag}: unexpected update before second pause: {other:?}"),
                    }
                }
                panic!("{tag}: transfer ended before second pause");
            })
            .await
            .expect("second pause timed out");
            assert!(saw_first_resumed, "{tag}: expected TransferUpdate::Resumed");
            let (paused_transferred, second_hint) = second_paused;
            let hint = second_hint.expect("second pause must persist a verified ResumeHint");
            assert_eq!(paused_transferred, hint.offset);
            assert!(
                hint.offset > 0 && hint.offset < payload.len() as u64,
                "{tag}: expected mid-file offset after clean reset, got {hint:?}"
            );

            let partial_len = std::fs::metadata(&hint.partial)
                .expect("partial file exists on disk")
                .len();
            assert_eq!(
                hint.offset, partial_len,
                "{tag}: fresh Ledger offset must equal actual partial file size (no stale pre-pause bytes)"
            );
            let persisted = read_record(Path::new(&hint.record))
                .await
                .expect("persisted PartialRecord must be readable");
            assert_eq!(persisted.confirmed_offset, hint.offset);
            let off = hint.offset as usize;
            let anchor = hint.offset.min(ANCHOR_LEN) as usize;
            assert_eq!(
                persisted.prefix_sha256,
                sha256_hex(&payload[..off]),
                "{tag}: fresh Ledger prefix SHA-256 must match bytes 0..offset cleanly"
            );
            assert_eq!(
                persisted.head_sha256.as_deref(),
                Some(sha256_hex(&payload[..anchor]).as_str()),
                "{tag}: fresh Ledger head SHA-256 must match leading anchor"
            );
            assert_eq!(
                persisted.tail_sha256.as_deref(),
                Some(sha256_hex(&payload[off - anchor..off]).as_str()),
                "{tag}: fresh Ledger tail SHA-256 must match trailing anchor"
            );

            // 3. Resume from that verified checkpoint to completion (also proves prepare_* accepts it).
            msg_tx.send(TaskMessage::Resume).unwrap();
            let end = tokio::time::timeout(Duration::from_secs(20), transfer_task)
                .await
                .expect("transfer completion timed out")
                .expect("transfer task did not panic");
            match end {
                End::Completed(bytes) => assert_eq!(bytes, payload.len() as u64),
                End::Failed(failure, _, _) => {
                    panic!("{tag}: expected Completed after verified resume, failed: {failure}");
                }
                End::Cancelled(_, _) => {
                    panic!("{tag}: expected Completed after verified resume, got Cancelled");
                }
            }
            assert_eq!(std::fs::read(&dst).unwrap(), payload);

            let _ = child.kill().await;
            let _ = std::fs::remove_file(&record_path);
            let _ = std::fs::remove_file(&record_tmp);
        }

        let _ = std::fs::remove_dir_all(&work_dir);
    }
}
