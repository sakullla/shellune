//! Files carried inside a terminal stream: ZMODEM and trzsz (R8).
//!
//! The crate is pure state machines. A pane hands every chunk of output to a
//! [`Detector`]; once a complete handshake is seen, the bytes from the handshake on go to
//! an [`InbandSession`] of the matching protocol, which answers with the bytes to write
//! back to the remote end and with the events the window shows (a file to choose,
//! progress, a finished file, a failure). Nothing here opens a file, a socket or a
//! window, so every protocol path is tested without one.
//!
//! The window drives a session with four kinds of call:
//!
//! - [`InbandSession::feed`] with every byte the remote end sent while the session runs;
//! - the answers to the session's questions: [`InbandSession::choose_upload`],
//!   [`InbandSession::confirm_save_location`], [`InbandSession::decide_incoming`] and
//!   [`InbandSession::supply`] (the bytes of a file being sent, read on request);
//! - [`InbandSession::cancel`] (the user stopped the transfer) and
//!   [`InbandSession::fail_locally`] (a local file could not be read or written);
//! - [`InbandSession::tick`], which ends a transfer the remote end stopped answering
//!   ([`NO_PROGRESS_TIMEOUT_SECS`]).
//!
//! Every call returns [`InbandEvent`]s in order. The last one of a session is always
//! [`InbandEvent::Finished`], which carries the bytes the session received but did not
//! consume — the terminal shows them as ordinary output.
//!
//! # Cancelling in the middle of a batch
//!
//! The window may cancel while events of an earlier call are still queued — the user
//! pressed Stop, or writing an [`InbandEvent::FileData`] failed and the window calls
//! [`InbandSession::fail_locally`]. Of those unhandled events it then
//!
//! - drops every one that would write to the remote end or to a file, or ask the user
//!   something: `Write`, `FileData`, `ReadFile`, the questions, `Progress`,
//!   `FileCompleted` and `FileSkipped`. A `Write` still queued (the `ZACK` after a
//!   data subpacket, say) would otherwise reach the remote shell after the cancel
//!   sequence;
//! - still handles a queued [`InbandEvent::Finished`] and shows its leftover. The
//!   session already ended with it: one read can carry a data subpacket, the remote
//!   end's abort and the shell prompt after it. The cancel then returns nothing, so
//!   that `Finished` is the only one the window gets, and dropping it would leave the
//!   pane waiting for an end that never comes, with the prompt lost.
//!
//! [`InbandEvent::outlives_a_cancel`] tells the two apart. [`InbandSession::cancel`]
//! and [`InbandSession::fail_locally`] are idempotent: on a session that already
//! finished (or, for ZMODEM, is already stopping, its cancel sequence sent) they
//! return nothing and write nothing. So a session returns `Finished` exactly once,
//! and it is always the last event the window handles.
//!
//! [`InbandSession::cancel_dropping`] and [`InbandSession::fail_locally_dropping`] do
//! all of this in one call: they take the unhandled events and return those the window
//! handles next, the kept `Finished` included. A kept `Finished` that reports
//! [`Outcome::Completed`] is reported with the cancel's outcome instead when part of
//! the transfer was lost: always after [`InbandSession::fail_locally_dropping`] (the
//! failed write or read was itself part of it), and after
//! [`InbandSession::cancel_dropping`] only when a `FileData` or `ReadFile` was among
//! the dropped events. A Stop that drops only progress, completion notices or a final
//! `Write` leaves every file saved, so that completion stands.
//!
//! ```
//! use std::collections::VecDeque;
//! use shellune_inband::{InbandEvent, InbandSession};
//!
//! /// Handles what one call to `session` returned.
//! fn handle(
//!     session: &mut InbandSession,
//!     events: Vec<InbandEvent>,
//!     mut save: impl FnMut(usize, u64, &[u8]) -> std::io::Result<()>,
//!     mut write_to_remote: impl FnMut(&[u8]),
//!     mut show: impl FnMut(&[u8]),
//! ) {
//!     let mut queue = VecDeque::from(events);
//!     while let Some(event) = queue.pop_front() {
//!         match event {
//!             InbandEvent::Write(bytes) => write_to_remote(&bytes),
//!             InbandEvent::FileData { index, offset, data } => {
//!                 if let Err(error) = save(index, offset, &data) {
//!                     // The rest of the batch is moot, except a Finished in it.
//!                     let unhandled = std::mem::take(&mut queue);
//!                     queue.extend(session.fail_locally_dropping(error.to_string(), unhandled));
//!                 }
//!             }
//!             InbandEvent::Finished { leftover, .. } => show(&leftover),
//!             _ => {}
//!         }
//!     }
//! }
//! ```
//!
//! A ZMODEM transfer that stops early (a cancel, a local failure, a timeout or an abort
//! by the remote end) does not finish at once: the remote program may still have frames
//! in flight, which are not terminal output. The session swallows them until the remote
//! end's own cancel sequence is followed by other output, or until the line stays quiet
//! for a second (at most ten seconds in all), and only then returns
//! [`InbandEvent::Finished`]. Meanwhile [`InbandSession::is_stopping`] is true and the
//! pane keeps calling [`InbandSession::feed`] and [`InbandSession::tick`].
//!
//! Text that reaches a ZMODEM download while the user still chooses does not end it by
//! itself (`sz -v` prints the name of the file it is about to send). Only when no header
//! follows within two seconds does the session take the remote `sz` to be gone (or the
//! line to have damaged its frame): it sends the cancel sequence and stops as above,
//! so the text reaches the terminal and no protocol byte does. An answer to the offer
//! given during that wait writes nothing: only the sender's next `ZFILE` carries it
//! (any other header merely ends the wait), and a cancel, a timeout or the end of the
//! session drops it.

mod crc;
pub mod detect;
pub mod trzsz;
pub mod zmodem;

use std::time::{Duration, Instant};

pub use crc::crc16;
pub use detect::{Detector, Handshake, Scan, TrzszHandshake};

/// ZMODEM's data link escape (`ZDLE`, the same byte as CAN).
pub const ZDLE: u8 = 0x18;

/// The prefix of every ZMODEM hex header: `**`, ZDLE, `B`.
pub const ZMODEM_HEX_PREFIX: &[u8] = b"**\x18B";

/// The prefix of a trzsz handshake line.
pub const TRZSZ_MAGIC_PREFIX: &[u8] = b"::TRZSZ:TRANSFER:";

/// How long a transfer may go without progress before it is abandoned, in seconds.
pub const NO_PROGRESS_TIMEOUT_SECS: u64 = 30;

/// What ZMODEM writes to abort a transfer: eight CANs (five end the remote side's
/// transfer) followed by as many backspaces, which erase them should the remote shell
/// echo them back.
pub const ZMODEM_CANCEL: &[u8] =
    b"\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08";

/// The protocol a handshake started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Zmodem,
    Trzsz,
}

/// Which way the files go, seen from this end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// The remote end receives (`rz`, `trz`): the user picks local files to send.
    Upload,
    /// The remote end sends (`sz`, `tsz`): the user picks where the files are saved.
    Download,
}

/// A local file or directory chosen for an upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutgoingFile {
    /// The name the remote end sees: the file name alone, or for a directory upload the
    /// path relative to the chosen directory's parent (`["dir", "sub", "a.txt"]`).
    pub path: Vec<String>,
    pub is_dir: bool,
    /// Bytes in the file (0 for a directory).
    pub size: u64,
    /// Modification time in seconds since the Unix epoch, when known.
    pub modified: Option<u64>,
    /// For trzsz directory uploads: which of the chosen paths this entry came from.
    pub path_id: u32,
}

impl OutgoingFile {
    /// A regular file sent under `name`.
    pub fn file(name: impl Into<String>, size: u64) -> Self {
        Self {
            path: vec![name.into()],
            is_dir: false,
            size,
            modified: None,
            path_id: 0,
        }
    }

    fn name(&self) -> &str {
        self.path.last().map(String::as_str).unwrap_or("")
    }
}

/// A file or directory the remote end offers, waiting for
/// [`InbandSession::decide_incoming`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingFile {
    /// Counts the remote end's entries from 0, in the order they arrive.
    pub index: usize,
    /// The path to save under, relative to the chosen save location. Components are
    /// already cleaned: no empty, `.` or `..` component and no separator inside one.
    pub path: Vec<String>,
    pub is_dir: bool,
    /// Bytes the remote end announced, when it announced any.
    pub size: Option<u64>,
    /// Modification time in seconds since the Unix epoch, when announced.
    pub modified: Option<u64>,
}

/// What to do with an [`IncomingFile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IncomingDecision {
    /// Receive it. `reported_name` is the name trzsz tells the remote end the file was
    /// saved under (after a rename); `None` reports the offered name.
    Accept { reported_name: Option<String> },
    /// Do not save it. ZMODEM tells the remote end to skip the file; trzsz cannot, so
    /// its bytes are received and dropped.
    Skip,
}

impl IncomingDecision {
    pub const ACCEPT: Self = Self::Accept {
        reported_name: None,
    };
}

/// What a session asks of the window, in the order it must be handled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InbandEvent {
    /// Write these bytes to the remote end, unmodified and before any later `Write`.
    Write(Vec<u8>),
    /// The remote end waits for files: call [`InbandSession::choose_upload`], or
    /// [`InbandSession::cancel`] when the user declines. `directory` is set when the
    /// remote end accepts whole directories (`trz -d`).
    ChooseUpload { directory: bool },
    /// The remote end is about to send: call [`InbandSession::confirm_save_location`]
    /// once the user picked where files go, or [`InbandSession::cancel`].
    ChooseSaveLocation,
    /// The remote end offers a file: call [`InbandSession::decide_incoming`].
    IncomingFile(IncomingFile),
    /// Bytes of incoming file `index`, to be written at `offset`.
    FileData {
        index: usize,
        offset: u64,
        data: Vec<u8>,
    },
    /// Read up to `len` bytes of outgoing file `index` from `offset` and hand them to
    /// [`InbandSession::supply`]. Fewer bytes mean the file ends there.
    ReadFile {
        index: usize,
        offset: u64,
        len: usize,
    },
    /// Bytes of file `index` transferred so far.
    Progress {
        index: usize,
        transferred: u64,
        total: Option<u64>,
    },
    /// File `index` arrived complete (an upload the remote end acknowledged, or a
    /// download whose last byte and check value arrived).
    FileCompleted { index: usize },
    /// File `index` was skipped (by the remote end, or by the user's decision).
    FileSkipped { index: usize },
    /// The session ended. `leftover` holds the bytes received after the protocol's end
    /// (for a transfer stopped early: after the remote end let go of the terminal);
    /// show them as ordinary output; frames the session recognises are kept out. When the remote
    /// program exits while the user still chooses, this arrives without an answer
    /// (for a ZMODEM download, after a short wait and a cancel; see the crate docs):
    /// close the dialog.
    Finished { outcome: Outcome, leftover: Vec<u8> },
}

impl InbandEvent {
    /// Whether the window still handles this event when it is left unhandled at an
    /// [`InbandSession::cancel`] or [`InbandSession::fail_locally`] (see the crate
    /// docs). Only [`InbandEvent::Finished`] is: the session already ended with it, and
    /// the cancel returns no other. Everything else — writes to the remote end or to a
    /// file, reads, questions and progress — is dropped.
    pub fn outlives_a_cancel(&self) -> bool {
        matches!(self, Self::Finished { .. })
    }
}

/// How a session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every offered file was transferred or skipped; `files` counts the transferred.
    Completed {
        files: usize,
    },
    /// The user cancelled (including declining to choose files or a save location).
    Cancelled,
    Failed(InbandError),
}

/// Why a session failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InbandError {
    #[error("the remote end stopped responding for {NO_PROGRESS_TIMEOUT_SECS} s")]
    Timeout,
    #[error("the remote end aborted the transfer")]
    RemoteAborted,
    #[error("the remote end reported: {0}")]
    Remote(String),
    #[error("unexpected protocol data: {0}")]
    Protocol(String),
    #[error("file {index} arrived damaged (check value mismatch)")]
    Checksum { index: usize },
    #[error("{0}")]
    Local(String),
}

/// A running ZMODEM or trzsz transfer.
#[derive(Debug)]
pub enum InbandSession {
    Zmodem(zmodem::ZmodemSession),
    Trzsz(trzsz::TrzszSession),
}

impl InbandSession {
    /// Starts the session a [`Detector`] found, handing it the handshake and every byte
    /// after it.
    pub fn start(handshake: Handshake) -> (Self, Vec<InbandEvent>) {
        match handshake.protocol {
            Protocol::Zmodem => {
                let (session, events) = zmodem::ZmodemSession::start(handshake);
                (Self::Zmodem(session), events)
            }
            Protocol::Trzsz => {
                let (session, events) = trzsz::TrzszSession::start(handshake);
                (Self::Trzsz(session), events)
            }
        }
    }

    pub fn protocol(&self) -> Protocol {
        match self {
            Self::Zmodem(_) => Protocol::Zmodem,
            Self::Trzsz(_) => Protocol::Trzsz,
        }
    }

    pub fn direction(&self) -> Direction {
        match self {
            Self::Zmodem(session) => session.direction(),
            Self::Trzsz(session) => session.direction(),
        }
    }

    /// Whether [`InbandEvent::Finished`] was already returned.
    pub fn is_finished(&self) -> bool {
        match self {
            Self::Zmodem(session) => session.is_finished(),
            Self::Trzsz(session) => session.is_finished(),
        }
    }

    /// The transfer stopped early and its outcome is settled, but the session still
    /// swallows what the remote end sends before [`InbandEvent::Finished`] (ZMODEM
    /// only; a trzsz session finishes at once). Questions asked before are moot.
    pub fn is_stopping(&self) -> bool {
        match self {
            Self::Zmodem(session) => session.is_stopping(),
            Self::Trzsz(_) => false,
        }
    }

    /// Bytes the remote end sent.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.feed(bytes),
            Self::Trzsz(session) => session.feed(bytes),
        }
    }

    /// The files to upload, answering [`InbandEvent::ChooseUpload`]. An empty list
    /// declines, like [`Self::cancel`].
    pub fn choose_upload(&mut self, files: Vec<OutgoingFile>) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.choose_upload(files),
            Self::Trzsz(session) => session.choose_upload(files),
        }
    }

    /// Answers [`InbandEvent::ChooseSaveLocation`].
    pub fn confirm_save_location(&mut self) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.confirm_save_location(),
            Self::Trzsz(session) => session.confirm_save_location(),
        }
    }

    /// Answers the pending [`InbandEvent::IncomingFile`].
    pub fn decide_incoming(&mut self, decision: IncomingDecision) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.decide_incoming(decision),
            Self::Trzsz(session) => session.decide_incoming(decision),
        }
    }

    /// Answers [`InbandEvent::ReadFile`] with the bytes read. A reply to an earlier
    /// request the session no longer waits for (ZMODEM rewound) is ignored.
    pub fn supply(&mut self, index: usize, offset: u64, data: &[u8]) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.supply(index, offset, data),
            Self::Trzsz(session) => session.supply(index, offset, data),
        }
    }

    /// The user stopped the transfer: tells the remote end and finishes (for ZMODEM,
    /// once the remote end let go of the terminal; see [`Self::is_stopping`]).
    /// Idempotent: a session that already finished, or is stopping, returns nothing
    /// and writes nothing. Of the events from earlier calls the window has not handled
    /// yet, only a queued [`InbandEvent::Finished`] is still handled (see the crate
    /// docs); [`Self::cancel_dropping`] does that filtering.
    pub fn cancel(&mut self) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.cancel(),
            Self::Trzsz(session) => session.cancel(),
        }
    }

    /// A local file could not be read or written: tells the remote end and fails.
    /// Idempotent like [`Self::cancel`], and unhandled events are treated the same way;
    /// [`Self::fail_locally_dropping`] does that filtering.
    pub fn fail_locally(&mut self, reason: impl Into<String>) -> Vec<InbandEvent> {
        let reason = reason.into();
        match self {
            Self::Zmodem(session) => session.fail_locally(reason),
            Self::Trzsz(session) => session.fail_locally(reason),
        }
    }

    /// [`Self::cancel`] while `unhandled` (events of earlier calls) are still queued:
    /// returns what the window handles next, in order — a `Finished` among `unhandled`,
    /// then what the cancel returned. Everything else in `unhandled` is dropped.
    pub fn cancel_dropping(
        &mut self,
        unhandled: impl IntoIterator<Item = InbandEvent>,
    ) -> Vec<InbandEvent> {
        let returned = self.cancel();
        after_cancel(unhandled, returned, Outcome::Cancelled, false)
    }

    /// [`Self::fail_locally`] while `unhandled` are still queued; see
    /// [`Self::cancel_dropping`].
    pub fn fail_locally_dropping(
        &mut self,
        reason: impl Into<String>,
        unhandled: impl IntoIterator<Item = InbandEvent>,
    ) -> Vec<InbandEvent> {
        let reason = reason.into();
        let returned = self.fail_locally(reason.clone());
        after_cancel(
            unhandled,
            returned,
            Outcome::Failed(InbandError::Local(reason)),
            true,
        )
    }

    /// Call regularly (a few times a second is plenty). Ends the transfer once the
    /// remote end has gone [`NO_PROGRESS_TIMEOUT_SECS`] without progress, and ends a
    /// stopping ZMODEM session once the line went quiet. Time spent waiting for the user
    /// or for a local read does not count, except that a ZMODEM upload ends when `rz`
    /// stops repeating its request while the user chooses files, and a ZMODEM download
    /// stops when text arrived while the user chose and no header followed it.
    pub fn tick(&mut self, now: Instant) -> Vec<InbandEvent> {
        match self {
            Self::Zmodem(session) => session.tick(now),
            Self::Trzsz(session) => session.tick(now),
        }
    }
}

/// The events the window handles after a cancel that returned `returned` while
/// `unhandled` were queued: a queued `Finished`, then `returned`. The `Finished`
/// reports `outcome` instead of a completion when part of the transfer was lost:
/// `lost` is already set (a local failure), or a dropped event carried file content.
fn after_cancel(
    unhandled: impl IntoIterator<Item = InbandEvent>,
    returned: Vec<InbandEvent>,
    outcome: Outcome,
    mut lost: bool,
) -> Vec<InbandEvent> {
    let mut kept = Vec::new();
    for event in unhandled {
        if event.outlives_a_cancel() {
            kept.push(event);
        } else if matches!(
            event,
            InbandEvent::FileData { .. } | InbandEvent::ReadFile { .. }
        ) {
            lost = true;
        }
    }
    let mut events: Vec<InbandEvent> = kept
        .into_iter()
        .map(|event| match event {
            InbandEvent::Finished {
                outcome: Outcome::Completed { .. },
                leftover,
            } if lost => InbandEvent::Finished {
                outcome: outcome.clone(),
                leftover,
            },
            event => event,
        })
        .collect();
    // A session that returned Finished returns nothing more, so at most one of the
    // two holds events.
    debug_assert!(events.is_empty() || returned.is_empty());
    events.extend(returned);
    events
}

/// Measures how long a session has waited on the remote end without progress.
#[derive(Debug, Default)]
pub(crate) struct Watchdog {
    since: Option<Instant>,
    progressed: bool,
    retries: u32,
}

/// What a quiet remote end calls for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quiet {
    No,
    /// Another [`RETRY_AFTER`] passed: repeat the last frame (ZMODEM's own timeout).
    Retry,
    /// [`NO_PROGRESS_TIMEOUT_SECS`] passed: give up.
    Expired,
}

/// How long ZMODEM waits before repeating its last frame.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(10);

impl Watchdog {
    pub(crate) fn progress(&mut self) {
        self.progressed = true;
    }

    /// How long the remote end has been silent. While the session waits on the window
    /// (`waiting_locally`) the clock restarts instead.
    pub(crate) fn check(&mut self, now: Instant, waiting_locally: bool) -> Quiet {
        match self.since {
            Some(since) if !waiting_locally && !self.progressed => {
                let quiet = now.saturating_duration_since(since);
                if quiet >= Duration::from_secs(NO_PROGRESS_TIMEOUT_SECS) {
                    Quiet::Expired
                } else if quiet >= RETRY_AFTER * (self.retries + 1) {
                    self.retries += 1;
                    Quiet::Retry
                } else {
                    Quiet::No
                }
            }
            _ => {
                self.since = Some(now);
                self.progressed = false;
                self.retries = 0;
                Quiet::No
            }
        }
    }

    pub(crate) fn expired(&mut self, now: Instant, waiting_locally: bool) -> bool {
        self.check(now, waiting_locally) == Quiet::Expired
    }
}

/// Cleans a path component the remote end chose so it names one entry inside the
/// save location: separators split it, `.`, `..` and empty parts are dropped.
pub(crate) fn clean_path<'a>(parts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    parts
        .into_iter()
        .flat_map(|part| part.split(['/', '\\']))
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(|part| {
            part.chars()
                .filter(|c| !c.is_control() && *c != ':')
                .collect::<String>()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_path_cannot_leave_the_save_location() {
        assert_eq!(clean_path(["../../etc/passwd"]), ["etc", "passwd"]);
        assert_eq!(clean_path(["C:\\x\\..\\y"]), ["C", "x", "y"]);
        assert_eq!(clean_path(["dir", ".", "a.txt"]), ["dir", "a.txt"]);
        assert!(clean_path(["..", ""]).is_empty());
    }

    #[test]
    fn a_cancel_keeps_only_a_queued_finished_and_reports_lost_content_as_its_outcome() {
        let data = InbandEvent::FileData {
            index: 0,
            offset: 0,
            data: vec![1],
        };
        let write = InbandEvent::Write(b"ack".to_vec());
        let finished = |outcome| InbandEvent::Finished {
            outcome,
            leftover: b"$ ".to_vec(),
        };
        // Nothing queued but writes and data: what the cancel returned is all.
        let cancel = vec![InbandEvent::Write(ZMODEM_CANCEL.to_vec())];
        assert_eq!(
            after_cancel(
                [data.clone(), write.clone()],
                cancel.clone(),
                Outcome::Cancelled,
                false
            ),
            cancel
        );
        // A queued remote abort is handled as it is.
        let aborted = finished(Outcome::Failed(InbandError::RemoteAborted));
        assert_eq!(
            after_cancel(
                [data.clone(), write.clone(), aborted.clone()],
                Vec::new(),
                Outcome::Cancelled,
                false
            ),
            [aborted]
        );
        // A local failure lost part of the transfer: a queued completion reports it.
        let local = Outcome::Failed(InbandError::Local("disk full".into()));
        let completed = finished(Outcome::Completed { files: 1 });
        assert_eq!(
            after_cancel(
                [write.clone(), completed.clone()],
                Vec::new(),
                local.clone(),
                true
            ),
            [finished(local)]
        );
        // A Stop that drops file content also reports the cancel's outcome.
        let read = InbandEvent::ReadFile {
            index: 0,
            offset: 0,
            len: 1,
        };
        for lost in [data, read] {
            assert_eq!(
                after_cancel(
                    [lost, completed.clone()],
                    Vec::new(),
                    Outcome::Cancelled,
                    false
                ),
                [finished(Outcome::Cancelled)]
            );
        }
        // A Stop that drops only notices and a final write leaves the completion.
        let notices = [
            InbandEvent::Progress {
                index: 0,
                transferred: 1,
                total: Some(1),
            },
            InbandEvent::FileCompleted { index: 0 },
            write,
            completed.clone(),
        ];
        assert_eq!(
            after_cancel(notices, Vec::new(), Outcome::Cancelled, false),
            [completed]
        );
    }

    #[test]
    fn the_watchdog_only_counts_silence_from_the_remote_end() {
        let start = Instant::now();
        let mut watchdog = Watchdog::default();
        assert!(!watchdog.expired(start, false));
        assert_eq!(
            watchdog.check(start + Duration::from_secs(10), false),
            Quiet::Retry
        );
        assert_eq!(
            watchdog.check(start + Duration::from_secs(15), false),
            Quiet::No
        );
        assert_eq!(
            watchdog.check(start + Duration::from_secs(20), false),
            Quiet::Retry
        );
        assert!(!watchdog.expired(start + Duration::from_secs(29), false));
        watchdog.progress();
        assert!(!watchdog.expired(start + Duration::from_secs(40), false));
        assert!(!watchdog.expired(start + Duration::from_secs(60), true));
        assert!(!watchdog.expired(start + Duration::from_secs(89), false));
        assert!(watchdog.expired(start + Duration::from_secs(90), false));
    }
}
