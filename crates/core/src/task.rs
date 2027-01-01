//! File transfer tasks (R10, R11, R17).
//!
//! A transfer reports progress and completion only for the task that owns the event
//! ([`TransferId`]), so a late or duplicated message from an earlier attempt can
//! never make a new task look finished.
//!
//! Three states are deliberately not the same thing, because the user must be able to
//! tell them apart:
//!
//! * [`TransferState::AwaitingOverwrite`] - the target already exists and nothing has
//!   been written yet. Writing waits until the user decides, so cancelling here leaves
//!   the original untouched;
//! * [`TransferState::Completed`] - the final name now refers to the transferred
//!   content. It is only reachable from [`TransferState::Running`], which is what stops
//!   "the temporary file was written" from being reported as a finished transfer;
//! * [`TransferState::Failed`] and [`TransferState::Cancelled`] - the transfer did not
//!   finish. Both carry the leftover path when a partial file could not be removed - or
//!   when the connection ended under a running task, whose worker can no longer report
//!   anything - so a residue is stated instead of being silently pretended away. A
//!   [`ResumeHint`] is attached only when that partial file has a durable checkpoint;
//!   a failure that cannot be checked carries none.
//!
//! [`TransferQueue::retry`] builds a new [`TransferId`]. It carries the failed task's
//! hint when one was recorded, and the worker must still re-check the bytes before it
//! may continue. [`TransferQueue::restart`] never carries a hint: a transfer that
//! cannot resume starts again at zero, and the failed task stays in the list.
//!
//! A task also names its protocol ([`TransferProtocol`]). SFTP is the default and the
//! only one that browses and resumes; traditional SCP copies a file, or one explicitly
//! chosen directory, over a real remote `scp` and has no checkpoint at all. Which of the
//! two moves a task's bytes is chosen by the user - on the host, or for the one transfer -
//! and is never decided by falling back after a failure.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::files::{join_path, parent_path};
use crate::ids::{SessionId, TransferId};

/// Which way bytes move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    /// Local file to the remote directory.
    Upload,
    /// Remote file to the local directory.
    Download,
}

impl TransferDirection {
    /// Short label used in the transfer list.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Upload => "Upload",
            Self::Download => "Download",
        }
    }
}

/// Which file-copy protocol a task uses (R10).
///
/// SFTP is the default and the only one that browses, resumes and checks a confirmed
/// prefix. Traditional SCP is the explicit alternative for a server that offers no SFTP
/// subsystem: it copies one file or, when the user chose it, one whole directory, and it
/// has none of the other properties. The difference is stated as a method here rather
/// than as an `if` in the view, so "SCP has no resume" cannot be answered differently in
/// two places:
///
/// * [`Self::resumes`] - false for SCP, which is why its tasks never carry a checkpoint
///   and the list never offers a resume or an offset for them;
/// * [`Self::browses`] - false for SCP: listing, creating, renaming and deleting stay
///   SFTP operations, and a window must not claim SCP did them;
/// * [`Self::copies_directories`] - true for both SFTP and SCP, where copying a
///   directory is an explicit choice the user makes, never something a file copy silently
///   does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferProtocol {
    /// The SFTP subsystem: browse, resume, copy files and directories.
    #[default]
    Sftp,
    /// The traditional SCP protocol: copy files and, when chosen, whole directories.
    Scp,
    /// ZMODEM inside the terminal stream (`rz`/`sz`, R8): files only, no resume.
    Zmodem,
    /// trzsz inside the terminal stream (`trz`/`tsz`, R8): files and, with `-d`,
    /// directories; no resume.
    Trzsz,
}

impl TransferProtocol {
    /// Short label used in the transfer list and the protocol switch.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Scp => "SCP",
            Self::Zmodem => "ZMODEM",
            Self::Trzsz => "trzsz",
        }
    }

    /// Whether a task of this protocol can continue a confirmed prefix.
    #[must_use]
    pub fn resumes(self) -> bool {
        matches!(self, Self::Sftp)
    }

    /// Whether this protocol can list, create, rename or delete.
    #[must_use]
    pub fn browses(self) -> bool {
        matches!(self, Self::Sftp)
    }

    /// Whether a directory can be copied as a whole, and only when asked.
    #[must_use]
    pub fn copies_directories(self) -> bool {
        matches!(self, Self::Sftp | Self::Scp | Self::Trzsz)
    }

    /// Whether the bytes travel inside the terminal stream rather than a channel of
    /// their own (R8). Such a transfer belongs to the pane that detected it.
    #[must_use]
    pub fn is_inband(self) -> bool {
        matches!(self, Self::Zmodem | Self::Trzsz)
    }
}

impl std::fmt::Display for TransferProtocol {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// The prefix of the file a transfer writes before the target's own name exists.
///
/// It is recognizable on purpose: a leftover of this shape names itself as a partial
/// transfer in a directory listing, without any other tool having to explain it. The
/// constant lives here because the temporary path is part of what a task is: a window
/// whose connection died still has to be able to say which file the task left.
pub const PARTIAL_PREFIX: &str = ".shellune-part-";

/// The temporary path a task writes before the target's own name exists.
///
/// The two directions mean two different file systems, so each is named the way it is
/// written: an upload writes beside its remote target with '/' separators, and a
/// download writes beside its local target with whatever separator this platform uses.
/// Both can be derived from the task alone, which is what lets a report name the
/// leftover of a transfer whose worker never came back.
#[must_use]
pub fn partial_path(direction: TransferDirection, destination: &str, id: TransferId) -> String {
    let name = format!("{PARTIAL_PREFIX}{id}");
    match direction {
        TransferDirection::Upload => match parent_path(destination) {
            Some(parent) if parent != "/" => join_path(&parent, &name),
            Some(_) => format!("/{name}"),
            None => name,
        },
        TransferDirection::Download => {
            let target = Path::new(destination);
            match target.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => {
                    parent.join(&name).to_string_lossy().into_owned()
                }
                _ => name,
            }
        }
    }
}

/// What the user decided about a target that already exists.
///
/// The default is neither: an existing target is never replaced until one of these is
/// chosen, and the transfer stays in [`TransferState::AwaitingOverwrite`] until then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverwriteChoice {
    /// Keep the existing target; the transfer ends without writing it.
    KeepExisting,
    /// Replace the existing target with the transferred content.
    Replace,
    /// Keep the existing target and write the transferred content beside it under a
    /// free name such as `name (1).ext` (R8). Offered only where the protocol can.
    Rename,
}

impl OverwriteChoice {
    /// Whether this choice lets the transfer write the target.
    #[must_use]
    pub fn replaces(self) -> bool {
        matches!(self, Self::Replace)
    }

    /// Whether the transfer still writes, under another name.
    #[must_use]
    pub fn renames(self) -> bool {
        matches!(self, Self::Rename)
    }
}

/// The numbered name beside `name` for `number`, in the form `stem (n).ext`.
///
/// A name without an extension gets the number at its end; a name that starts with a
/// dot keeps it as part of the stem. `number` starts at 1 for the first copy.
#[must_use]
pub fn numbered_target_name(name: &str, number: u64) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    };
    format!("{stem} ({number}){extension}")
}

/// The first free name beside `name` in the form `stem (n).ext`, checked by `taken`.
///
/// `n` starts at 1. A name without an extension gets the number at its end; a name
/// that starts with a dot keeps it as part of the stem.
#[must_use]
pub fn renamed_target(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut number: u64 = 1;
    loop {
        let candidate = numbered_target_name(name, number);
        if !taken(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// Why a partial file must not be continued.
///
/// Each case is a reason to transfer again from the start, never a reason to pretend
/// the old offset still counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResumeRefusal {
    /// The source size, time or bytes are not the ones that were checkpointed.
    SourceChanged,
    /// Identity or the checkpoint itself could not be checked.
    Unverifiable,
    /// The target cannot be opened without truncating, or cannot seek.
    Unsupported,
    /// The partial file is missing, short, or does not hold the checkpointed bytes.
    PartialDamaged,
}

impl std::fmt::Display for ResumeRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::SourceChanged => "the source changed, so the partial file was not resumed",
            Self::Unverifiable => "the partial file could not be checked, so it was not resumed",
            Self::Unsupported => {
                "the target cannot resume, so the transfer did not continue from the partial file"
            }
            Self::PartialDamaged => "the partial file is damaged, so it was not resumed",
        };
        formatter.write_str(message)
    }
}

/// Where a confirmed prefix lives, and which checkpoint describes it.
///
/// The hint is not progress. A later attempt may continue only after it has read the
/// source and the partial file again and both still match this checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeHint {
    /// The partial file that holds the confirmed prefix.
    pub partial: String,
    /// The checkpoint record written beside that attempt.
    pub record: String,
    /// Bytes that were flushed and recorded.
    pub offset: u64,
    /// Which checkpoint generation this hint refers to.
    pub generation: u64,
}

/// The checkpoint stored next to a partial file.
///
/// It names the attempt that wrote the prefix, both paths, the source size, whichever
/// of mtime or a full-content hash could be recorded, the hash of the confirmed
/// prefix, the offset and the generation. A resume reads this and then reads the
/// files again; the record alone is not proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialRecord {
    /// The task that first wrote this partial file.
    pub transfer: TransferId,
    /// Which way the bytes were moving.
    pub direction: TransferDirection,
    /// Source path at the time of the checkpoint.
    pub source: String,
    /// Destination path at the time of the checkpoint.
    pub destination: String,
    /// Size of the source when the checkpoint was written.
    pub source_size: u64,
    /// Source mtime, in unix seconds, when the source provided one.
    #[serde(default)]
    pub source_modified_unix: Option<u64>,
    /// SHA-256 of the whole source, lowercase hex, when no mtime was available.
    #[serde(default)]
    pub content_sha256: Option<String>,
    /// SHA-256 of the confirmed prefix, lowercase hex. May be empty when a resumed
    /// checkpoint was advanced using bounded head/tail anchors without re-reading the
    /// full prefix over the network.
    #[serde(default)]
    pub prefix_sha256: String,
    /// SHA-256 of the leading bounded anchor window (`0..min(64 KiB, confirmed_offset)`),
    /// lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha256: Option<String>,
    /// SHA-256 of the trailing bounded anchor window
    /// (`confirmed_offset - min(64 KiB, confirmed_offset)..confirmed_offset`), lowercase hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_sha256: Option<String>,
    /// Bytes covered by the checkpoint hashes.
    pub confirmed_offset: u64,
    /// Generation of this partial file. A newer file must not reuse an older one.
    pub generation: u64,
}

/// Why a transfer did not complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferFailure {
    /// The local source file could not be read.
    SourceUnreadable,
    /// The remote path does not exist.
    NotFound,
    /// The remote side refused the operation.
    PermissionDenied,
    /// The remote disk is full.
    NoSpace,
    /// The connection went away during the transfer.
    ConnectionLost,
    /// The transfer was refused because the target existed and overwrite was not confirmed.
    OverwriteNotConfirmed,
    /// The final rename or replacement failed; the target state must be re-checked.
    FinalizeFailed,
    /// The local destination could not be written.
    DestinationUnwritable,
    /// The server refused the operation for a reason of its own, quoted as it gave it.
    Refused {
        /// What the server said, so the reason is specific instead of guessed at.
        reason: String,
    },
    /// A resume was requested and refused before any further byte was written.
    ResumeRefused {
        /// Why the partial file was not continued.
        reason: ResumeRefusal,
    },
    /// The remote program cancelled or aborted the transfer (an in-band `rz`/`sz`
    /// or `trz`/`tsz` that stopped, R8).
    RemoteAborted,
}

impl std::fmt::Display for TransferFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::SourceUnreadable => "the source file could not be read",
            Self::NotFound => "the target path does not exist",
            Self::PermissionDenied => "the server refused the operation",
            Self::NoSpace => "the server has no space left",
            Self::ConnectionLost => "the connection was lost during the transfer",
            Self::OverwriteNotConfirmed => {
                "the target already exists and overwrite was not confirmed"
            }
            Self::FinalizeFailed => {
                "the target could not be replaced; its state must be re-checked"
            }
            Self::DestinationUnwritable => "the local destination could not be written",
            Self::Refused { reason } => {
                return write!(formatter, "the server refused the transfer: {reason}");
            }
            Self::ResumeRefused { reason } => return write!(formatter, "{reason}"),
            Self::RemoteAborted => "the remote program stopped the transfer",
        };
        formatter.write_str(message)
    }
}

impl TransferFailure {
    /// Whether this failure says the connection itself is gone.
    #[must_use]
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::ConnectionLost)
    }
}

/// Progress and outcome of one transfer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferState {
    /// Accepted but not started.
    Queued,
    /// The target exists and nothing has been written into it yet.
    ///
    /// `total` is the source size when it is known. The transfer is held here until the
    /// user picks an [`OverwriteChoice`]; cancelling from here never touches the target.
    AwaitingOverwrite {
        /// Full size of the source, when known.
        total: Option<u64>,
    },
    /// Running; `total` is `None` when the size is unknown.
    Running {
        /// Bytes written so far.
        transferred: u64,
        /// Full size, when known.
        total: Option<u64>,
    },
    /// Paused by the user; may be resumed from the recorded checkpoint or cancelled.
    Paused {
        /// Bytes written so far.
        transferred: u64,
        /// Full size, when known.
        total: Option<u64>,
        /// A checkpoint that may be resumed from, when one was recorded.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
    /// Finished: the target exists with the transferred content.
    Completed {
        /// Final byte count.
        bytes: u64,
    },
    /// Did not finish.
    Failed {
        /// Why it stopped.
        failure: TransferFailure,
        /// A partial file left behind: one that could not be removed, or the temporary
        /// file a running task was writing when its connection ended.
        residue: Option<String>,
        /// A checkpoint that may be resumed, only when the partial file was kept for that.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
    /// Cancelled by the user.
    Cancelled {
        /// A partial file left behind, when it could not be removed or was kept to resume.
        residue: Option<String>,
        /// A checkpoint that may be resumed, only when the partial file was kept for that.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
}

impl TransferState {
    /// Whether the transfer is over and cannot change again.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::Failed { .. } | Self::Cancelled { .. }
        )
    }

    /// Whether the state claims the target content is complete.
    #[must_use]
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }

    /// Whether the transfer is waiting for the user to decide about an existing target.
    #[must_use]
    pub fn is_awaiting_overwrite(&self) -> bool {
        matches!(self, Self::AwaitingOverwrite { .. })
    }

    /// Whether the transfer is paused by the user.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Paused { .. })
    }

    /// The failure behind this state, when it failed.
    #[must_use]
    pub fn failure(&self) -> Option<&TransferFailure> {
        match self {
            Self::Failed { failure, .. } => Some(failure),
            _ => None,
        }
    }

    /// The partial file that was left behind, when one was.
    ///
    /// A path here means "this is not the target content": it is shown to the user
    /// instead of being hidden, because a partial file nobody mentions is worse than one
    /// that is named. A worker that removed the file it could not keep reports nothing;
    /// a worker that could not remove it names it, and so does a task whose connection
    /// ended while it was writing, because its worker never came back to say anything.
    #[must_use]
    pub fn residue(&self) -> Option<&str> {
        match self {
            Self::Failed { residue, .. } | Self::Cancelled { residue, .. } => residue.as_deref(),
            _ => None,
        }
    }

    /// The checkpoint a later attempt may try to continue, when the partial file was kept.
    #[must_use]
    pub fn resume(&self) -> Option<&ResumeHint> {
        match self {
            Self::Paused { resume, .. }
            | Self::Failed { resume, .. }
            | Self::Cancelled { resume, .. } => resume.as_ref(),
            _ => None,
        }
    }

    /// Bytes written so far, when the transfer reported any.
    #[must_use]
    pub fn transferred(&self) -> Option<u64> {
        match self {
            Self::Running { transferred, .. } | Self::Paused { transferred, .. } => {
                Some(*transferred)
            }
            _ => None,
        }
    }

    /// Full size, when the transfer knows it.
    #[must_use]
    pub fn total(&self) -> Option<u64> {
        match self {
            Self::AwaitingOverwrite { total }
            | Self::Running { total, .. }
            | Self::Paused { total, .. } => *total,
            Self::Completed { bytes } => Some(*bytes),
            Self::Queued | Self::Failed { .. } | Self::Cancelled { .. } => None,
        }
    }

    /// How far the transfer is, in thousandths, when both numbers are known.
    ///
    /// A percentage is a claim about the whole, so it exists only when the total does: a
    /// transfer of unknown size reports `None` and the view prints bytes instead.
    #[must_use]
    pub fn permille(&self) -> Option<u16> {
        let (transferred, total) = match self {
            Self::Running { transferred, total }
            | Self::Paused {
                transferred, total, ..
            } => (*transferred, *total),
            Self::Completed { .. } => return Some(1000),
            _ => return None,
        };
        let total = total?;
        if total == 0 {
            return Some(1000);
        }
        let scaled = transferred.saturating_mul(1000) / total;
        Some(u16::try_from(scaled.min(1000)).unwrap_or(1000))
    }
}

/// A change reported by the transfer worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferUpdate {
    /// The worker started moving bytes.
    Started,
    /// The target already exists, so the worker stopped before writing it.
    TargetExists {
        /// Full size of the source, when known.
        total: Option<u64>,
        /// Last modification time of the source, in seconds since the Unix epoch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_modified: Option<u64>,
        /// Size of the existing target, when the protocol could read it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_size: Option<u64>,
        /// Last modification time of the existing target, in unix seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_modified: Option<u64>,
    },
    /// The user allowed the existing target to be replaced.
    OverwriteConfirmed,
    /// Bytes were written.
    Progress {
        /// Bytes written so far.
        transferred: u64,
        /// Full size, when known.
        total: Option<u64>,
    },
    /// The transfer was paused by the user.
    Paused {
        /// Bytes written so far.
        transferred: u64,
        /// Full size, when known.
        total: Option<u64>,
        /// A checkpoint that may be resumed from, when one was flushed.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
    /// A paused transfer resumed moving bytes.
    Resumed,
    /// The target was finalized.
    Completed {
        /// Final byte count.
        bytes: u64,
    },
    /// The transfer failed.
    Failed {
        /// Why it stopped.
        failure: TransferFailure,
        /// A partial file that could not be removed, or that was kept to resume.
        residue: Option<String>,
        /// A checkpoint kept with that partial file, when it is safe to try again.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
    /// The user cancelled the transfer.
    Cancelled {
        /// A partial file that could not be removed, or that was kept to resume.
        residue: Option<String>,
        /// A checkpoint kept with that partial file, when it is safe to try again.
        #[serde(default)]
        resume: Option<ResumeHint>,
    },
    /// A confirmed prefix was flushed. This is not progress by itself.
    Checkpoint(ResumeHint),
}

/// A transfer update tagged with the task it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferEvent {
    /// The task that produced the update.
    pub transfer: TransferId,
    /// What happened.
    pub update: TransferUpdate,
}

impl TransferEvent {
    /// A started event for one task.
    #[must_use]
    pub fn started(transfer: TransferId) -> Self {
        Self {
            transfer,
            update: TransferUpdate::Started,
        }
    }

    /// Progress reported by one task.
    #[must_use]
    pub fn progress(transfer: TransferId, transferred: u64, total: Option<u64>) -> Self {
        Self {
            transfer,
            update: TransferUpdate::Progress { transferred, total },
        }
    }

    /// The news that the target exists and writing waits for a decision.
    #[must_use]
    pub fn target_exists(transfer: TransferId, total: Option<u64>) -> Self {
        Self::target_exists_with(transfer, total, None, None, None)
    }

    /// The news that the target exists, with the sizes and times the conflict dialog
    /// compares. A value the protocol could not read stays `None` and is shown as unknown.
    #[must_use]
    pub fn target_exists_with(
        transfer: TransferId,
        total: Option<u64>,
        source_modified: Option<u64>,
        existing_size: Option<u64>,
        existing_modified: Option<u64>,
    ) -> Self {
        Self {
            transfer,
            update: TransferUpdate::TargetExists {
                total,
                source_modified,
                existing_size,
                existing_modified,
            },
        }
    }

    /// A paused event for one task.
    #[must_use]
    pub fn paused(
        transfer: TransferId,
        transferred: u64,
        total: Option<u64>,
        resume: Option<ResumeHint>,
    ) -> Self {
        Self {
            transfer,
            update: TransferUpdate::Paused {
                transferred,
                total,
                resume,
            },
        }
    }

    /// A resumed event for one task.
    #[must_use]
    pub fn resumed(transfer: TransferId) -> Self {
        Self {
            transfer,
            update: TransferUpdate::Resumed,
        }
    }
}

/// Why a transfer update was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransferUpdateError {
    /// The update arrived for a task that already finished.
    #[error("the transfer already finished")]
    Finished,
    /// The update does not fit the current state.
    #[error("the transfer is {state} and cannot accept {update}")]
    Illegal {
        /// Current state label.
        state: &'static str,
        /// Requested update label.
        update: &'static str,
    },
    /// A progress report went backwards.
    #[error("progress cannot decrease from {current} to {reported} bytes")]
    NonMonotonic {
        /// Bytes already reported.
        current: u64,
        /// Bytes in this report.
        reported: u64,
    },
}

impl TransferState {
    fn label(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::AwaitingOverwrite { .. } => "awaiting the overwrite decision",
            Self::Running { .. } => "running",
            Self::Paused { .. } => "paused",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled { .. } => "cancelled",
        }
    }
}

impl TransferUpdate {
    fn label(&self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::TargetExists { .. } => "an existing target",
            Self::OverwriteConfirmed => "the overwrite confirmation",
            Self::Progress { .. } => "progress",
            Self::Paused { .. } => "pause",
            Self::Resumed => "resume",
            Self::Completed { .. } => "completion",
            Self::Failed { .. } => "failure",
            Self::Cancelled { .. } => "cancellation",
            Self::Checkpoint(_) => "a checkpoint",
        }
    }
}

/// What the conflict dialog can compare when a target already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ConflictDetails {
    source_modified: Option<u64>,
    existing_size: Option<u64>,
    existing_modified: Option<u64>,
}

/// One upload or download task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    id: TransferId,
    session: SessionId,
    direction: TransferDirection,
    source: String,
    destination: String,
    /// Which protocol moves the bytes. Absent in records written before the choice
    /// existed, which is the SFTP default a saved record meant.
    #[serde(default)]
    protocol: TransferProtocol,
    /// Whether a directory source is copied as a whole, with its contents.
    ///
    /// Only ever true because the user asked for it: a copy of a directory that was
    /// not explicitly marked recursive is refused, never expanded into a tree.
    #[serde(default)]
    recursive: bool,
    state: TransferState,
    /// Last durable checkpoint reported while the task was running.
    ///
    /// A queued retry copies a hint into here so the worker can re-check it. It is not
    /// progress: the state stays queued until the worker reports real bytes.
    #[serde(default)]
    checkpoint: Option<ResumeHint>,
    /// Sizes and times reported with the existing target of a conflict, until answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conflict: Option<ConflictDetails>,
}

impl Transfer {
    /// Creates a queued transfer over the default protocol (SFTP).
    #[must_use]
    pub fn queued(
        session: SessionId,
        direction: TransferDirection,
        source: impl Into<String>,
        destination: impl Into<String>,
    ) -> Self {
        Self::queued_over(
            session,
            TransferProtocol::Sftp,
            direction,
            source,
            destination,
        )
    }

    /// Creates a queued transfer over one explicitly chosen protocol.
    #[must_use]
    pub fn queued_over(
        session: SessionId,
        protocol: TransferProtocol,
        direction: TransferDirection,
        source: impl Into<String>,
        destination: impl Into<String>,
    ) -> Self {
        Self {
            id: TransferId::new(),
            session,
            direction,
            source: source.into(),
            destination: destination.into(),
            protocol,
            recursive: false,
            state: TransferState::Queued,
            checkpoint: None,
            conflict: None,
        }
    }

    /// The same task, copied as a directory with its contents.
    ///
    /// Set only after the user chose recursion; the worker refuses a directory source
    /// without it instead of copying a tree nobody asked for.
    #[must_use]
    pub fn with_recursive(mut self, recursive: bool) -> Self {
        self.recursive = recursive && self.protocol.copies_directories();
        self
    }

    /// Which protocol moves the bytes.
    #[must_use]
    pub fn protocol(&self) -> TransferProtocol {
        self.protocol
    }

    /// Whether the source directory is copied as a whole.
    #[must_use]
    pub fn is_recursive(&self) -> bool {
        self.recursive
    }

    /// Identifier that tags every event of this task.
    #[must_use]
    pub fn id(&self) -> TransferId {
        self.id
    }

    /// Last modification time of the source reported with the conflict, in unix seconds.
    #[must_use]
    pub fn conflict_source_modified(&self) -> Option<u64> {
        self.conflict.and_then(|details| details.source_modified)
    }

    /// Size of the existing target reported with the conflict, when it could be read.
    #[must_use]
    pub fn conflict_existing_size(&self) -> Option<u64> {
        self.conflict.and_then(|details| details.existing_size)
    }

    /// Last modification time of the existing target reported with the conflict.
    #[must_use]
    pub fn conflict_existing_modified(&self) -> Option<u64> {
        self.conflict.and_then(|details| details.existing_modified)
    }

    /// Session the transfer belongs to.
    #[must_use]
    pub fn session(&self) -> SessionId {
        self.session
    }

    /// Direction of the transfer.
    #[must_use]
    pub fn direction(&self) -> TransferDirection {
        self.direction
    }

    /// Source path, local or remote depending on the direction.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Destination path, remote or local depending on the direction.
    #[must_use]
    pub fn destination(&self) -> &str {
        &self.destination
    }

    /// The temporary path this task writes before the target's own name exists.
    ///
    /// It is derivable from the task alone, which is why the window can name the file a
    /// task was writing even when the connection ended before the worker could report
    /// anything.
    #[must_use]
    pub fn partial_path(&self) -> String {
        partial_path(self.direction, &self.destination, self.id)
    }

    /// The checkpoint a worker should re-check before continuing, when there is one.
    ///
    /// A running task's checkpoint and a finished task's recorded hint are the same
    /// fact: bytes already confirmed. Neither one is a claim that the target is complete.
    /// A protocol that does not resume answers `None` even if a record from elsewhere
    /// still carries a hint, so no resume entry can appear for it.
    #[must_use]
    pub fn resume_hint(&self) -> Option<&ResumeHint> {
        // A completed task has nothing left to resume; the checkpoint it passed on the
        // way is history, and offering "resume" on it read as an unfinished copy.
        if !self.protocol.resumes() || matches!(self.state, TransferState::Completed { .. }) {
            return None;
        }
        self.state.resume().or(self.checkpoint.as_ref())
    }

    /// The partial file this task may have left on disk when its connection ended.
    ///
    /// Only a task that was running can have created a partial file: a queued task has
    /// not been started, and one waiting for an answer about an existing target has
    /// written nothing at all, so neither names a residue. A resume writes the partial
    /// file named by its checkpoint, which belongs to the attempt that started that file,
    /// not the id of the attempt that is continuing it. A first transfer has no such
    /// checkpoint yet, so the name is the temporary file derived from this task.
    ///
    /// The two protocols write into different files, and the difference is stated here
    /// rather than guessed by the view: SFTP writes a temporary file beside the target,
    /// while a traditional SCP upload writes into the target's own name - the protocol
    /// has no rename - so its residue *is* the target. An SCP download still writes a
    /// local temporary file first, because renaming is a local operation.
    ///
    /// The path is where the bytes were going, not a file this crate has looked at.
    #[must_use]
    pub fn residue_on_loss(&self) -> Option<String> {
        match self.state {
            TransferState::Running { .. } | TransferState::Paused { .. } => {
                Some(match (self.protocol, self.direction) {
                    (TransferProtocol::Scp, TransferDirection::Upload) => self.destination.clone(),
                    _ => self.writing_partial(),
                })
            }
            _ => None,
        }
    }

    /// The partial file a running task is writing into.
    ///
    /// The checkpoint names that file once a resume or a published prefix exists. Until
    /// then the only name available is the one derived from this task's own id.
    fn writing_partial(&self) -> String {
        self.checkpoint
            .as_ref()
            .map(|hint| hint.partial.clone())
            .filter(|partial| !partial.is_empty())
            .unwrap_or_else(|| self.partial_path())
    }

    /// Current state.
    #[must_use]
    pub fn state(&self) -> &TransferState {
        &self.state
    }

    /// Whether the task is still able to change, which is when it can be cancelled.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.state.is_finished()
    }

    /// Completes the transfer only while running, and only when the byte count is
    /// consistent with the progress already reported.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError`] when the transfer already finished, is not
    /// running, or reports fewer bytes than already transferred.
    pub fn complete(&mut self, bytes: u64) -> Result<(), TransferUpdateError> {
        if let TransferState::Running { transferred, .. } = self.state
            && bytes < transferred
        {
            return Err(TransferUpdateError::NonMonotonic {
                current: transferred,
                reported: bytes,
            });
        }
        self.apply_update(TransferUpdate::Completed { bytes })
    }

    /// Fails the transfer from any unfinished state.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError::Finished`] when the transfer already ended.
    pub fn fail(&mut self, failure: TransferFailure) -> Result<(), TransferUpdateError> {
        self.apply_update(TransferUpdate::Failed {
            failure,
            residue: None,
            resume: None,
        })
    }

    /// Fails the transfer and names the partial file it left behind.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError::Finished`] when the transfer already ended.
    pub fn fail_with(
        &mut self,
        failure: TransferFailure,
        residue: Option<String>,
        resume: Option<ResumeHint>,
    ) -> Result<(), TransferUpdateError> {
        self.apply_update(TransferUpdate::Failed {
            failure,
            residue,
            resume,
        })
    }

    /// Cancels the transfer from any unfinished state.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError::Finished`] when the transfer already ended.
    pub fn cancel(&mut self) -> Result<(), TransferUpdateError> {
        self.apply_update(TransferUpdate::Cancelled {
            residue: None,
            resume: None,
        })
    }

    /// Cancels the transfer and names the partial file it left behind.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError::Finished`] when the transfer already ended.
    pub fn cancel_with(
        &mut self,
        residue: Option<String>,
        resume: Option<ResumeHint>,
    ) -> Result<(), TransferUpdateError> {
        self.apply_update(TransferUpdate::Cancelled { residue, resume })
    }

    /// Pauses an active transfer, keeping its latest progress and checkpoint.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError`] when the transfer is finished or cannot be paused.
    pub fn pause(&mut self) -> Result<(), TransferUpdateError> {
        let (transferred, total) = match self.state {
            TransferState::Running { transferred, total } => (transferred, total),
            TransferState::Queued => (0, None),
            TransferState::Paused {
                transferred, total, ..
            } => (transferred, total),
            _ => {
                return Err(if self.state.is_finished() {
                    TransferUpdateError::Finished
                } else {
                    TransferUpdateError::Illegal {
                        state: self.state.label(),
                        update: "pause",
                    }
                });
            }
        };
        let resume = self.checkpoint.clone();
        self.apply_update(TransferUpdate::Paused {
            transferred,
            total,
            resume,
        })
    }

    /// Resumes a paused transfer.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError`] when the transfer is not paused.
    pub fn resume(&mut self) -> Result<(), TransferUpdateError> {
        self.apply_update(TransferUpdate::Resumed)
    }

    /// Applies a worker update if it belongs to this task.
    ///
    /// Returns `false` for an event that carries another [`TransferId`], which is how
    /// a late message from a previous attempt is dropped instead of overwriting the
    /// state of a newer task.
    ///
    /// # Errors
    ///
    /// Returns [`TransferUpdateError`] when the update belongs to this task but does
    /// not fit its current state.
    pub fn apply(&mut self, event: TransferEvent) -> Result<bool, TransferUpdateError> {
        if event.transfer != self.id {
            return Ok(false);
        }
        self.apply_update(event.update)?;
        Ok(true)
    }

    /// Whether `next` is a confirmed prefix further along than the one already recorded.
    ///
    /// An empty offset is not a checkpoint. A later event that does not move the
    /// confirmed offset forward is not a reason to replace the hint the task already has.
    fn further_checkpoint(current: Option<&ResumeHint>, next: &ResumeHint) -> bool {
        if next.offset == 0 || next.partial.is_empty() {
            return false;
        }
        match current {
            None => true,
            Some(current) => next.offset > current.offset && next.generation >= current.generation,
        }
    }

    /// Adopts a settlement that arrived after this task was already failed or cancelled.
    ///
    /// The window may freeze a task at the last checkpoint it has seen, while the worker
    /// is still flushing a later prefix into the same partial file. That later checkpoint
    /// is the one a resume can check. The outcome itself does not change: a failure stays
    /// a failure, a cancellation stays a cancellation, and a settlement with no further
    /// checkpoint leaves the hint that is already there.
    fn adopt_later_checkpoint(&mut self, update: &TransferUpdate) -> bool {
        let current = match &self.state {
            TransferState::Failed { resume, .. } | TransferState::Cancelled { resume, .. } => {
                resume.clone()
            }
            _ => return false,
        };
        let hint = match update {
            TransferUpdate::Failed { resume, .. } | TransferUpdate::Cancelled { resume, .. } => {
                resume.clone()
            }
            TransferUpdate::Checkpoint(hint) => Some(hint.clone()),
            _ => return false,
        };
        let Some(hint) = hint.filter(|hint| Self::further_checkpoint(current.as_ref(), hint))
        else {
            return false;
        };
        // The path the list shows is the file the checkpoint names. A derived name from
        // the current task id is a different file when this attempt is a resume.
        let residue = Some(hint.partial.clone());
        self.checkpoint = Some(hint.clone());
        match &self.state {
            TransferState::Failed { failure, .. } => {
                let failure = failure.clone();
                self.state = TransferState::Failed {
                    failure,
                    residue,
                    resume: Some(hint),
                };
            }
            TransferState::Cancelled { .. } => {
                self.state = TransferState::Cancelled {
                    residue,
                    resume: Some(hint),
                };
            }
            _ => return false,
        }
        true
    }

    fn apply_update(&mut self, update: TransferUpdate) -> Result<(), TransferUpdateError> {
        if self.adopt_later_checkpoint(&update) {
            return Ok(());
        }
        match (&self.state, &update) {
            (TransferState::Queued, TransferUpdate::Started) => {
                self.state = TransferState::Running {
                    transferred: 0,
                    total: None,
                };
            }
            (TransferState::Queued, TransferUpdate::Progress { transferred, total }) => {
                self.state = TransferState::Running {
                    transferred: *transferred,
                    total: *total,
                };
            }
            (
                TransferState::Queued | TransferState::AwaitingOverwrite { .. },
                TransferUpdate::TargetExists {
                    total,
                    source_modified,
                    existing_size,
                    existing_modified,
                },
            ) => {
                self.state = TransferState::AwaitingOverwrite { total: *total };
                self.conflict = Some(ConflictDetails {
                    source_modified: *source_modified,
                    existing_size: *existing_size,
                    existing_modified: *existing_modified,
                });
            }
            (TransferState::AwaitingOverwrite { total }, TransferUpdate::OverwriteConfirmed) => {
                // Nothing was written while the question was open, so the transfer
                // starts at zero bytes with the size it already knew.
                self.state = TransferState::Running {
                    transferred: 0,
                    total: *total,
                };
            }
            (TransferState::AwaitingOverwrite { .. }, TransferUpdate::Started) => {
                self.state = TransferState::Running {
                    transferred: 0,
                    total: None,
                };
            }
            (
                TransferState::Running { transferred, .. },
                TransferUpdate::Progress {
                    transferred: reported,
                    total,
                },
            ) => {
                if reported < transferred {
                    return Err(TransferUpdateError::NonMonotonic {
                        current: *transferred,
                        reported: *reported,
                    });
                }
                self.state = TransferState::Running {
                    transferred: *reported,
                    total: total.or(*total),
                };
            }
            (TransferState::Running { .. }, TransferUpdate::Completed { bytes }) => {
                self.state = TransferState::Completed { bytes: *bytes };
            }
            (
                TransferState::Queued,
                TransferUpdate::Paused {
                    transferred,
                    total,
                    resume,
                },
            ) => {
                if let Some(hint) = resume
                    && hint.offset > 0
                {
                    self.checkpoint = Some(hint.clone());
                }
                let effective_resume = resume.clone().or_else(|| self.checkpoint.clone());
                self.state = TransferState::Paused {
                    transferred: *transferred,
                    total: *total,
                    resume: effective_resume,
                };
            }
            (
                TransferState::Running {
                    transferred: current,
                    total: current_total,
                },
                TransferUpdate::Paused {
                    transferred,
                    total,
                    resume,
                },
            ) => {
                if let Some(hint) = resume
                    && hint.offset > 0
                {
                    self.checkpoint = Some(hint.clone());
                }
                let effective_resume = resume.clone().or_else(|| self.checkpoint.clone());
                self.state = TransferState::Paused {
                    transferred: (*transferred).max(*current),
                    total: (*total).or(*current_total),
                    resume: effective_resume,
                };
            }
            (
                TransferState::Paused {
                    transferred: current,
                    total: current_total,
                    resume: current_resume,
                },
                TransferUpdate::Paused {
                    transferred,
                    total,
                    resume,
                },
            ) => {
                if let Some(hint) = resume
                    && Self::further_checkpoint(self.checkpoint.as_ref(), hint)
                {
                    self.checkpoint = Some(hint.clone());
                }
                let next_resume = resume
                    .clone()
                    .filter(|hint| Self::further_checkpoint(current_resume.as_ref(), hint))
                    .or_else(|| current_resume.clone())
                    .or_else(|| self.checkpoint.clone());
                self.state = TransferState::Paused {
                    transferred: (*transferred).max(*current),
                    total: (*total).or(*current_total),
                    resume: next_resume,
                };
            }
            (
                TransferState::Paused {
                    transferred, total, ..
                },
                TransferUpdate::Resumed | TransferUpdate::Started,
            ) => {
                self.state = TransferState::Running {
                    transferred: *transferred,
                    total: *total,
                };
            }
            // In-flight progress ticks emitted before the worker observes a pause
            // update the byte counter without unpausing; only an explicit Resumed
            // (or Started) event transitions back to Running.
            (
                TransferState::Paused {
                    transferred: current,
                    total: current_total,
                    resume,
                },
                TransferUpdate::Progress {
                    transferred: reported,
                    total,
                },
            ) => {
                if reported < current {
                    return Err(TransferUpdateError::NonMonotonic {
                        current: *current,
                        reported: *reported,
                    });
                }
                self.state = TransferState::Paused {
                    transferred: *reported,
                    total: (*total).or(*current_total),
                    resume: resume.clone(),
                };
            }
            (TransferState::Running { .. }, TransferUpdate::Checkpoint(hint)) => {
                // A checkpoint names bytes already flushed. It does not move the
                // progress number; the next progress report does that.
                if hint.offset > 0 {
                    self.checkpoint = Some(hint.clone());
                }
            }
            (
                TransferState::Paused {
                    transferred,
                    total,
                    resume,
                },
                TransferUpdate::Checkpoint(hint),
            ) => {
                if Self::further_checkpoint(self.checkpoint.as_ref(), hint) {
                    self.checkpoint = Some(hint.clone());
                }
                let next_resume = if Self::further_checkpoint(resume.as_ref(), hint) {
                    Some(hint.clone())
                } else {
                    resume.clone().or_else(|| self.checkpoint.clone())
                };
                self.state = TransferState::Paused {
                    transferred: *transferred,
                    total: *total,
                    resume: next_resume,
                };
            }
            (
                TransferState::Queued
                | TransferState::AwaitingOverwrite { .. }
                | TransferState::Running { .. }
                | TransferState::Paused { .. },
                TransferUpdate::Failed {
                    failure,
                    residue,
                    resume,
                },
            ) => {
                if let Some(hint) = resume {
                    self.checkpoint = Some(hint.clone());
                }
                self.state = TransferState::Failed {
                    failure: failure.clone(),
                    residue: residue.clone(),
                    resume: resume.clone(),
                };
            }
            (
                TransferState::Queued
                | TransferState::AwaitingOverwrite { .. }
                | TransferState::Running { .. }
                | TransferState::Paused { .. },
                TransferUpdate::Cancelled { residue, resume },
            ) => {
                if let Some(hint) = resume {
                    self.checkpoint = Some(hint.clone());
                }
                self.state = TransferState::Cancelled {
                    residue: residue.clone(),
                    resume: resume.clone(),
                };
            }
            // A cancellation the window already reported can still learn which partial
            // file survived it: the outcome does not change, only the detail, and a
            // residue the user is never told about would be the one thing worse than the
            // file itself. A checkpoint arrives the same way, and only then.
            (
                TransferState::Cancelled {
                    residue: previous,
                    resume: None,
                },
                TransferUpdate::Cancelled { residue, resume },
            ) if residue.is_some() || resume.is_some() => {
                if let Some(hint) = resume {
                    self.checkpoint = Some(hint.clone());
                }
                self.state = TransferState::Cancelled {
                    residue: residue.clone().or_else(|| previous.clone()),
                    resume: resume.clone(),
                };
            }
            (state, _) if state.is_finished() => {
                return Err(TransferUpdateError::Finished);
            }
            (state, update) => {
                return Err(TransferUpdateError::Illegal {
                    state: state.label(),
                    update: update.label(),
                });
            }
        }
        Ok(())
    }
}

/// Every transfer task the window knows about, in the order they were started.
///
/// The queue is the single place that decides which task an event belongs to, which
/// tasks a session owns and which of them are still running, so a session that closes
/// cancels exactly its own work and nothing else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferQueue {
    transfers: Vec<Transfer>,
}

impl TransferQueue {
    /// An empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a task and returns the identifier its events must carry.
    pub fn add(&mut self, transfer: Transfer) -> TransferId {
        let id = transfer.id();
        self.transfers.push(transfer);
        id
    }

    /// Every task, oldest first.
    #[must_use]
    pub fn transfers(&self) -> &[Transfer] {
        &self.transfers
    }

    /// One task, by identifier.
    #[must_use]
    pub fn get(&self, id: TransferId) -> Option<&Transfer> {
        self.transfers.iter().find(|transfer| transfer.id() == id)
    }

    /// Whether this queue still holds a task with this identifier.
    #[must_use]
    pub fn contains(&self, id: TransferId) -> bool {
        self.get(id).is_some()
    }

    /// Tasks that belong to one session, active or not.
    pub fn for_session(&self, session: SessionId) -> impl Iterator<Item = &Transfer> {
        self.transfers
            .iter()
            .filter(move |transfer| transfer.session() == session)
    }

    /// How many tasks of one session are still able to change.
    #[must_use]
    pub fn active_count(&self, session: SessionId) -> usize {
        self.for_session(session)
            .filter(|transfer| transfer.is_active())
            .count()
    }

    /// Tasks that are still able to change, oldest first.
    #[must_use]
    pub fn active(&self) -> Vec<&Transfer> {
        self.transfers
            .iter()
            .filter(|transfer| transfer.is_active())
            .collect()
    }

    /// Tasks waiting for the user to decide about an existing target.
    #[must_use]
    pub fn awaiting_overwrite(&self) -> Vec<&Transfer> {
        self.transfers
            .iter()
            .filter(|transfer| transfer.state().is_awaiting_overwrite())
            .collect()
    }

    /// Applies an event to the task it belongs to.
    ///
    /// Returns the identifier of the task that changed, or `None` when no task in this
    /// queue owns the event - which is what a late message from a closed or replaced
    /// task looks like, and why it cannot touch anything else.
    pub fn apply(&mut self, event: &TransferEvent) -> Option<TransferId> {
        let transfer = self
            .transfers
            .iter_mut()
            .find(|transfer| transfer.id() == event.transfer)?;
        let applied = transfer.apply(event.clone()).unwrap_or(false);
        applied.then_some(transfer.id())
    }

    /// Cancels one task, returning whether it was still active.
    ///
    /// The state is set here so the list cannot keep showing a running task whose
    /// worker was told to stop; the worker's own cancellation event then carries the
    /// residue, when it found any.
    pub fn cancel(&mut self, id: TransferId) -> bool {
        let Some(transfer) = self.transfers.iter_mut().find(|task| task.id() == id) else {
            return false;
        };
        if !transfer.is_active() {
            return false;
        }
        transfer.cancel().is_ok()
    }

    /// Pauses one active task, returning whether it transitioned to paused.
    pub fn pause(&mut self, id: TransferId) -> bool {
        let Some(transfer) = self.transfers.iter_mut().find(|task| task.id() == id) else {
            return false;
        };
        if !transfer.protocol().resumes() {
            return false;
        }
        transfer.pause().is_ok()
    }

    /// Resumes one paused task, returning whether it transitioned back to running.
    pub fn resume(&mut self, id: TransferId) -> bool {
        let Some(transfer) = self.transfers.iter_mut().find(|task| task.id() == id) else {
            return false;
        };
        if !transfer.state().is_paused() {
            return false;
        }
        transfer.resume().is_ok()
    }

    /// Cancels every active task of one session, returning the identifiers to tell.
    ///
    /// This is what closing a session does: the tasks of that session end, and the
    /// tasks of every other session keep running. A checkpoint the worker already
    /// reported stays on the task, because the connection is about to go away and
    /// cannot be relied on to send that fact again. A task with no checkpoint is
    /// cancelled without one, and does not invent an offset.
    pub fn cancel_session(&mut self, session: SessionId) -> Vec<TransferId> {
        self.transfers
            .iter_mut()
            .filter(|transfer| transfer.session() == session && transfer.is_active())
            .filter_map(|transfer| {
                let id = transfer.id();
                let resume = transfer.checkpoint.clone().filter(|hint| hint.offset > 0);
                // A running resume is writing the checkpoint's partial file. A running
                // first transfer is writing the temporary file of its own id. A queued
                // task with a checkpoint has not started this attempt, but the partial
                // file from the attempt it continues is still the one to name.
                let residue = transfer.residue_on_loss().or_else(|| {
                    resume
                        .as_ref()
                        .and_then(|hint| (!hint.partial.is_empty()).then(|| hint.partial.clone()))
                });
                transfer.cancel_with(residue, resume).ok().map(|()| id)
            })
            .collect()
    }

    /// Reports every active task of a session as failed, returning their identifiers.
    ///
    /// A connection that ended cannot leave a task claiming it is still moving bytes,
    /// so the tasks of that session end with it and say why. A task that was running
    /// also names the temporary file it was writing ([Transfer::residue_on_loss]): its
    /// worker died with the connection and cannot report it, and a partial file the user
    /// is never told about outlives the session that produced it.
    pub fn fail_session(
        &mut self,
        session: SessionId,
        failure: TransferFailure,
    ) -> Vec<TransferId> {
        self.transfers
            .iter_mut()
            .filter(|transfer| transfer.session() == session && transfer.is_active())
            .filter_map(|transfer| {
                let id = transfer.id();
                let residue = transfer.residue_on_loss();
                // The last checkpoint already reported is what the list can say at once.
                // The worker may still settle a later flushed prefix; that event replaces
                // this hint when it names a further confirmed offset, and a task that
                // never checkpointed does not invent one.
                let resume = residue
                    .as_ref()
                    .and_then(|_| transfer.checkpoint.clone())
                    .filter(|hint| hint.offset > 0);
                transfer
                    .fail_with(failure.clone(), residue, resume)
                    .ok()
                    .map(|()| id)
            })
            .collect()
    }

    /// Starts a new task for the same two paths, over the same protocol.
    ///
    /// The returned task has its own [`TransferId`] and stays queued. When the failed
    /// task recorded a checkpoint, the new task carries that hint so the worker can
    /// re-check it; the hint is not progress. Without a hint the new task has nothing
    /// to continue, which is a transfer from the first byte. A protocol that has no
    /// resume - SCP - never carries one, so a retry of it is a transfer again in full.
    #[must_use]
    pub fn retry(&self, id: TransferId) -> Option<Transfer> {
        self.get(id).map(|failed| {
            let mut next = Transfer::queued_over(
                failed.session(),
                failed.protocol(),
                failed.direction(),
                failed.source(),
                failed.destination(),
            )
            .with_recursive(failed.is_recursive());
            next.checkpoint = failed
                .protocol()
                .resumes()
                .then(|| failed.state().resume().cloned())
                .flatten();
            next
        })
    }

    /// Starts a new task from the first byte, ignoring any checkpoint.
    ///
    /// This is the explicit re-transfer: the previous failure stays in the queue, and
    /// the new task must not display the old offset.
    #[must_use]
    pub fn restart(&self, id: TransferId) -> Option<Transfer> {
        self.get(id)
            .filter(|failed| !failed.state().is_success())
            .map(|failed| {
                Transfer::queued_over(
                    failed.session(),
                    failed.protocol(),
                    failed.direction(),
                    failed.source(),
                    failed.destination(),
                )
                .with_recursive(failed.is_recursive())
            })
    }

    /// Drops one task from the list, which is what the view's own dismissal does.
    pub fn remove(&mut self, id: TransferId) -> bool {
        let before = self.transfers.len();
        self.transfers.retain(|transfer| transfer.id() != id);
        self.transfers.len() != before
    }

    /// Removes every finished task (completed, failed or cancelled) across all sessions,
    /// leaving queued, running and overwrite-prompt tasks untouched.
    pub fn clear_finished(&mut self) -> usize {
        let before = self.transfers.len();
        self.transfers
            .retain(|transfer| !transfer.state().is_finished());
        before - self.transfers.len()
    }

    /// Removes one finished task; a task still running or waiting is kept.
    pub fn remove_finished(&mut self, id: TransferId) -> bool {
        let before = self.transfers.len();
        self.transfers
            .retain(|transfer| transfer.id() != id || !transfer.state().is_finished());
        before != self.transfers.len()
    }

    /// Removes every finished task belonging to one session, leaving active tasks and
    /// other sessions untouched.
    pub fn clear_finished_for_session(&mut self, session: SessionId) -> usize {
        let before = self.transfers.len();
        self.transfers
            .retain(|transfer| transfer.session() != session || !transfer.state().is_finished());
        before - self.transfers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload() -> Transfer {
        Transfer::queued(
            SessionId::new(),
            TransferDirection::Upload,
            "C:/work/report.txt",
            "/home/deploy/report.txt",
        )
    }

    #[test]
    fn an_existing_target_holds_the_transfer_until_the_user_decides() {
        let mut transfer = upload();
        let id = transfer.id();
        transfer
            .apply(TransferEvent::target_exists(id, Some(2048)))
            .expect("the existing target applies");
        assert_eq!(
            transfer.state(),
            &TransferState::AwaitingOverwrite { total: Some(2048) }
        );
        assert!(transfer.state().is_awaiting_overwrite());
        assert!(!transfer.state().is_success());
        assert!(!transfer.state().is_finished());
        assert_eq!(
            transfer.state().transferred(),
            None,
            "nothing was written while the question was open"
        );

        // Writing the temporary file is not the same as finishing: a transfer that is
        // waiting for the decision cannot jump straight to completed.
        assert_eq!(
            transfer.complete(2048),
            Err(TransferUpdateError::Illegal {
                state: "awaiting the overwrite decision",
                update: "completion",
            })
        );
        assert!(!transfer.state().is_success());

        transfer
            .apply(TransferEvent {
                transfer: id,
                update: TransferUpdate::OverwriteConfirmed,
            })
            .expect("the confirmation applies");
        assert_eq!(
            transfer.state(),
            &TransferState::Running {
                transferred: 0,
                total: Some(2048),
            }
        );
        transfer.complete(2048).expect("completion applies");
        assert!(transfer.state().is_success());

        // A real conflict report carries both sides' size and mtime for the dialog, and a
        // value a protocol could not read stays unknown rather than guessed (R4).
        let mut described = upload();
        let id = described.id();
        described
            .apply(TransferEvent::target_exists_with(
                id,
                Some(2048),
                Some(1_700_000_100),
                Some(1024),
                Some(1_700_000_000),
            ))
            .expect("the detailed conflict applies");
        assert_eq!(described.conflict_source_modified(), Some(1_700_000_100));
        assert_eq!(described.conflict_existing_size(), Some(1024));
        assert_eq!(described.conflict_existing_modified(), Some(1_700_000_000));
        let mut partial = upload();
        let id = partial.id();
        partial
            .apply(TransferEvent::target_exists(id, Some(2048)))
            .expect("an old report applies");
        assert_eq!(partial.conflict_existing_size(), None);
        assert_eq!(partial.conflict_existing_modified(), None);
        // Numbered copies share one rule for every protocol (R4).
        assert_eq!(numbered_target_name("report.txt", 1), "report (1).txt");
        assert_eq!(
            numbered_target_name("archive.tar.gz", 2),
            "archive.tar (2).gz"
        );
        assert_eq!(numbered_target_name(".env", 3), ".env (3)");
        assert_eq!(
            renamed_target("report.txt", |name| name == "report (1).txt"),
            "report (2).txt"
        );
    }

    fn hint(offset: u64) -> ResumeHint {
        ResumeHint {
            partial: format!("/home/deploy/{PARTIAL_PREFIX}kept"),
            record: "C:/temp/kept.json".to_owned(),
            offset,
            generation: 1,
        }
    }

    /// A resume writes the original partial file, then the connection ends.
    fn running_resume(session: SessionId, earlier: ResumeHint) -> (TransferQueue, TransferId) {
        let mut queue = TransferQueue::new();
        let previous = queue.add(Transfer::queued(
            session,
            TransferDirection::Upload,
            "C:/work/report.txt",
            "/home/deploy/report.txt",
        ));
        queue
            .apply(&TransferEvent::progress(
                previous,
                earlier.offset,
                Some(8192),
            ))
            .expect("the original progress applies");
        queue
            .apply(&TransferEvent {
                transfer: previous,
                update: TransferUpdate::Checkpoint(earlier.clone()),
            })
            .expect("the original checkpoint applies");
        queue.fail_session(session, TransferFailure::ConnectionLost);
        let next = queue.retry(previous).expect("the failure can be retried");
        let id = queue.add(next);
        queue
            .apply(&TransferEvent::progress(id, earlier.offset, Some(8192)))
            .expect("the resume has started");
        (queue, id)
    }

    #[test]
    fn a_later_settlement_replaces_the_checkpoint_frozen_at_disconnect() {
        let session = SessionId::new();
        let stale = hint(1024);
        let (mut queue, id) = running_resume(session, stale.clone());
        let invented = queue.get(id).expect("the resume is listed").partial_path();
        assert_ne!(
            invented, stale.partial,
            "a resume's own id does not name the partial file it writes"
        );
        assert_eq!(
            queue.get(id).and_then(|task| task.residue_on_loss()),
            Some(stale.partial.clone()),
            "the file being written is the checkpoint's partial, not the new id"
        );

        queue.fail_session(session, TransferFailure::ConnectionLost);
        let frozen = queue.get(id).expect("the task stays listed");
        assert_eq!(
            frozen.state().failure(),
            Some(&TransferFailure::ConnectionLost)
        );
        assert_eq!(frozen.state().resume(), Some(&stale));
        assert_eq!(frozen.state().residue(), Some(stale.partial.as_str()));
        assert!(!frozen.state().is_success());

        let flushed = ResumeHint {
            offset: 4096,
            ..stale.clone()
        };
        assert_eq!(
            queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Failed {
                    failure: TransferFailure::ConnectionLost,
                    residue: Some(flushed.partial.clone()),
                    resume: Some(flushed.clone()),
                },
            }),
            Some(id),
            "the worker's later settlement is applied"
        );
        let settled = queue.get(id).expect("the task stays listed");
        assert_eq!(settled.state().resume(), Some(&flushed));
        assert_eq!(settled.state().residue(), Some(flushed.partial.as_str()));
        assert_eq!(
            settled.state().failure(),
            Some(&TransferFailure::ConnectionLost)
        );
        assert!(!settled.state().is_success());
        assert_eq!(
            queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Completed { bytes: 8192 },
            }),
            None,
            "a settlement cannot be turned into a completed transfer"
        );
        assert!(
            !queue
                .get(id)
                .expect("the task stays listed")
                .state()
                .is_success()
        );

        // An older checkpoint, and one that confirms nothing, leave the flushed prefix.
        assert_eq!(
            queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Cancelled {
                    residue: Some(stale.partial.clone()),
                    resume: Some(stale.clone()),
                },
            }),
            None
        );
        assert_eq!(
            queue.apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Failed {
                    failure: TransferFailure::ConnectionLost,
                    residue: Some(invented),
                    resume: None,
                },
            }),
            None
        );
        let kept = queue.get(id).expect("the task stays listed");
        assert_eq!(kept.state().resume(), Some(&flushed));
        assert_eq!(kept.state().residue(), Some(flushed.partial.as_str()));
        assert!(matches!(kept.state(), TransferState::Failed { .. }));

        let resumed = queue.retry(id).expect("the flushed prefix can be retried");
        assert_eq!(resumed.resume_hint(), Some(&flushed));
        assert_eq!(resumed.state(), &TransferState::Queued);
        assert!(resumed.state().transferred().is_none());
    }

    #[test]
    fn closing_a_session_accepts_a_later_settlement_for_that_session_only() {
        let first = SessionId::new();
        let second = SessionId::new();
        let stale = hint(1024);
        let (mut queue, id) = running_resume(first, stale.clone());
        let other = queue.add(Transfer::queued(
            second,
            TransferDirection::Download,
            "/home/deploy/keep.bin",
            "C:/work/keep.bin",
        ));
        queue
            .apply(&TransferEvent::progress(other, 64, Some(128)))
            .expect("the other session reports its own progress");

        let stopped = queue.cancel_session(first);
        assert_eq!(stopped, vec![id]);
        assert_eq!(
            queue
                .get(id)
                .and_then(|task| task.state().residue().map(str::to_owned)),
            Some(stale.partial.clone())
        );
        assert_eq!(queue.active_count(second), 1);

        let flushed = ResumeHint {
            offset: 3072,
            ..stale
        };
        queue
            .apply(&TransferEvent {
                transfer: id,
                update: TransferUpdate::Cancelled {
                    residue: Some(flushed.partial.clone()),
                    resume: Some(flushed.clone()),
                },
            })
            .expect("the worker's settlement applies");
        let closed = queue.get(id).expect("the task stays listed");
        assert!(matches!(closed.state(), TransferState::Cancelled { .. }));
        assert_eq!(closed.state().resume(), Some(&flushed));
        assert_eq!(closed.state().residue(), Some(flushed.partial.as_str()));
        assert!(!closed.state().is_success());
        assert_eq!(
            queue.get(other).and_then(|task| task.state().transferred()),
            Some(64),
            "the other session's transfer is still running"
        );
    }

    /// A queued SCP upload of one file.
    fn scp_upload(recursive: bool) -> Transfer {
        Transfer::queued_over(
            SessionId::new(),
            TransferProtocol::Scp,
            TransferDirection::Upload,
            "C:/work/report.txt",
            "/home/deploy/report.txt",
        )
        .with_recursive(recursive)
    }

    #[test]
    fn an_scp_task_never_reports_a_checkpoint_or_a_resume_entry() {
        let mut task = scp_upload(false);
        let id = task.id();
        task.apply(TransferEvent::started(id))
            .expect("start applies");
        task.apply(TransferEvent {
            transfer: id,
            update: TransferUpdate::Checkpoint(hint(1024)),
        })
        .expect("the checkpoint applies to the state");
        assert!(
            task.resume_hint().is_none(),
            "SCP has no resume, so nothing may offer one"
        );
        task.fail(TransferFailure::ConnectionLost)
            .expect("failure applies");
        let mut queue = TransferQueue::new();
        let failed = queue.add(task);
        let retried = queue.retry(failed).expect("a failure can be repeated");
        assert_eq!(retried.protocol(), TransferProtocol::Scp);
        assert!(
            retried.resume_hint().is_none(),
            "a repeated SCP copy starts from the first byte and asks about the target again"
        );
        assert_eq!(retried.state(), &TransferState::Queued);
    }

    #[test]
    fn a_running_sftp_transfer_can_pause_resume_and_report_residue_on_session_loss() {
        let mut queue = TransferQueue::new();
        let transfer = upload();
        let id = transfer.id();
        let session = transfer.session();
        let partial = transfer.partial_path();
        queue.add(transfer);

        assert!(queue.apply(&TransferEvent::started(id)).is_some());
        assert!(
            queue
                .apply(&TransferEvent::progress(id, 500, Some(1000)))
                .is_some()
        );
        let hint = ResumeHint {
            partial: partial.clone(),
            record: format!("{partial}.checkpoint"),
            offset: 500,
            generation: 1,
        };
        assert!(
            queue
                .apply(&TransferEvent {
                    transfer: id,
                    update: TransferUpdate::Checkpoint(hint.clone()),
                })
                .is_some()
        );

        assert!(queue.pause(id));
        let paused = queue.get(id).expect("listed");
        assert!(paused.state().is_paused());
        assert!(!paused.state().is_finished());
        assert!(paused.is_active());
        assert_eq!(paused.state().transferred(), Some(500));
        assert_eq!(paused.state().total(), Some(1000));
        assert_eq!(paused.state().permille(), Some(500));
        assert_eq!(paused.resume_hint(), Some(&hint));
        assert_eq!(paused.residue_on_loss().as_deref(), Some(partial.as_str()));

        // An in-flight Progress tick while paused updates bytes without unpausing.
        assert!(
            queue
                .apply(&TransferEvent::progress(id, 550, Some(1000)))
                .is_some()
        );
        assert!(
            queue.get(id).expect("listed").state().is_paused(),
            "in-flight progress must not flip Paused back to Running"
        );
        assert_eq!(
            queue.get(id).expect("listed").state().transferred(),
            Some(550)
        );

        // Resume transitions back to running and accepts further progress.
        assert!(queue.resume(id));
        assert!(matches!(
            queue.get(id).expect("listed").state(),
            TransferState::Running {
                transferred: 550,
                total: Some(1000),
            }
        ));
        assert!(
            queue
                .apply(&TransferEvent::progress(id, 750, Some(1000)))
                .is_some()
        );

        // Pausing again and then losing the session fails with residue & checkpoint preserved.
        let later_hint = ResumeHint {
            partial: partial.clone(),
            record: format!("{partial}.checkpoint"),
            offset: 750,
            generation: 2,
        };
        assert!(
            queue
                .apply(&TransferEvent::paused(
                    id,
                    750,
                    Some(1000),
                    Some(later_hint.clone()),
                ))
                .is_some()
        );
        let failed = queue.fail_session(session, TransferFailure::ConnectionLost);
        assert_eq!(failed, vec![id]);
        let task = queue.get(id).expect("listed");
        assert_eq!(task.state().residue(), Some(partial.as_str()));
        assert_eq!(task.resume_hint(), Some(&later_hint));

        // SCP cannot be paused via queue.pause because it does not support resume.
        let scp_id = queue.add(scp_upload(false));
        queue.apply(&TransferEvent::started(scp_id));
        assert!(!queue.pause(scp_id));
    }
}
