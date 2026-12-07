//! ZMODEM sender and receiver state machines run against each other: one plays the
//! pane, the other the remote `sz`/`rz`. Bytes travel through a link that can split
//! and damage them; the files must arrive with the same content hash.

mod common;

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use common::Pane;

use sha2::{Digest, Sha256};
use shellune_inband::zmodem::frame::{
    Escaper, Format, Header, ZCRCW, bin_header, hex_header, kind, subpacket,
};
use shellune_inband::{
    Detector, Direction, InbandError, InbandEvent, InbandSession, IncomingDecision, Outcome,
    OutgoingFile, ZMODEM_CANCEL,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Local,
    Remote,
}

struct Link {
    /// Splits every write into pieces of at most this many bytes (pseudo-random sizes).
    max_piece: usize,
    /// Damages one byte in the middle of the n-th remote-to-local write of 4 KiB or more.
    damage_remote_write: Option<usize>,
    damaged: bool,
    seed: u64,
}

impl Link {
    fn whole() -> Self {
        Self {
            max_piece: usize::MAX,
            damage_remote_write: None,
            damaged: false,
            seed: 0x9e37_79b9_7f4a_7c15,
        }
    }

    fn pieces(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        if self.max_piece == usize::MAX {
            return vec![bytes.to_vec()];
        }
        let mut pieces = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            let len = 1 + (self.seed as usize) % self.max_piece;
            let (piece, tail) = rest.split_at(len.min(rest.len()));
            pieces.push(piece.to_vec());
            rest = tail;
        }
        pieces
    }
}

/// What lrzsz writes when it aborts: ten CANs and ten backspaces.
const LRZSZ_CANIT: &[u8] =
    b"\x18\x18\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08\x08\x08";

const PROMPT: &[u8] = b"\r\nuser@host:~$ ";

/// Runs both ends until nothing is left to deliver. `start` goes to `first`. Once the
/// remote program ends (finished, or stopping and so about to exit), its shell prints
/// a prompt; like lrzsz, a program that did not complete writes its cancel sequence
/// first.
fn run(local: &mut Pane, remote: &mut Pane, first: Side, start: Vec<u8>, link: &mut Link) {
    let mut queue = VecDeque::from([(first, start)]);
    let mut big_remote_writes = 0;
    let mut prompted = false;
    let mut steps = 0;
    while let Some((side, mut bytes)) = queue.pop_front() {
        steps += 1;
        assert!(steps < 1_000_000, "the transfer does not converge");
        if side == Side::Local && bytes.len() >= 4096 {
            big_remote_writes += 1;
            if link.damage_remote_write == Some(big_remote_writes) {
                let middle = bytes.len() / 2;
                bytes[middle] ^= 0x20;
                link.damaged = true;
            }
        }
        for piece in link.pieces(&bytes) {
            let (pane, other) = match side {
                Side::Local => (&mut *local, Side::Remote),
                Side::Remote => (&mut *remote, Side::Local),
            };
            let reply = pane.receive(&piece);
            if !reply.is_empty() {
                queue.push_back((other, reply));
            }
        }
        let stopping = remote
            .session
            .as_ref()
            .is_some_and(|session| session.is_stopping());
        if !prompted && (stopping || remote.outcome.is_some()) {
            prompted = true;
            if stopping {
                // The remote program exits: its session ends on the quiet line.
                let now = Instant::now();
                assert!(remote.tick(now).is_empty());
                assert!(remote.tick(now + Duration::from_secs(1)).is_empty());
                assert!(remote.outcome.is_some());
            }
            let mut exit = Vec::new();
            if stopping
                || matches!(
                    remote.outcome,
                    Some(Outcome::Failed(_) | Outcome::Cancelled)
                )
            {
                exit.extend_from_slice(LRZSZ_CANIT);
            }
            exit.extend_from_slice(PROMPT);
            queue.push_back((Side::Local, exit));
        }
    }
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    // Every byte value, in an order that changes with the seed.
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 8) as u8)
        .collect()
}

fn files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("empty.txt", Vec::new()),
        ("one.bin", vec![0x18]),
        ("subpacket.bin", content(1024, 1)),
        ("odd.bin", content(1025, 2)),
        ("large.bin", content(200_003, 3)),
    ]
}

fn hash(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

fn assert_same_files(sent: &[(&str, Vec<u8>)], received: &BTreeMap<usize, (Vec<String>, Vec<u8>)>) {
    assert_eq!(received.len(), sent.len());
    for ((name, content), (path, got)) in sent.iter().zip(received.values()) {
        assert_eq!(path, &vec![name.to_string()]);
        assert_eq!(hash(got), hash(content), "{name}");
    }
}

fn zrqinit() -> Vec<u8> {
    hex_header(Header::new(kind::ZRQINIT))
}

/// The pane receives what a remote `sz` sends.
fn download(link: &mut Link) -> (Pane, Pane) {
    let mut local = Pane::default();
    let mut remote = Pane::sending(&files());
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    run(&mut local, &mut remote, Side::Local, start, link);
    (local, remote)
}

#[test]
fn a_download_of_several_files_arrives_intact() {
    let (local, remote) = download(&mut Link::whole());
    assert_eq!(local.outcome, Some(Outcome::Completed { files: 5 }));
    assert_eq!(remote.outcome, Some(Outcome::Completed { files: 5 }));
    assert_same_files(&files(), &local.downloads);
    // Text before the handshake and after the transfer reaches the terminal; nothing
    // of the protocol does.
    assert_eq!(local.terminal, b"sz *\r\n\r\nuser@host:~$ ");
    let progress = local.events.iter().rev().find_map(|event| match event {
        InbandEvent::Progress {
            index: 4,
            transferred,
            total,
        } => Some((*transferred, *total)),
        _ => None,
    });
    assert_eq!(progress, Some((200_003, Some(200_003))));
}

#[test]
fn an_upload_to_a_remote_rz_arrives_intact() {
    let mut local = Pane::sending(&files());
    let mut remote = Pane::default();
    // The remote `rz` speaks first; here the remote state machine is started the way
    // the pane's is, and its ZRINIT reaches the pane.
    run(
        &mut local,
        &mut remote,
        Side::Remote,
        zrqinit(),
        &mut Link::whole(),
    );
    assert_eq!(local.outcome, Some(Outcome::Completed { files: 5 }));
    assert_eq!(remote.outcome, Some(Outcome::Completed { files: 5 }));
    assert_same_files(&files(), &remote.downloads);
    assert!(
        local
            .events
            .contains(&InbandEvent::ChooseUpload { directory: false })
    );
    // Only the remote shell's prompt after `rz` exits reaches the terminal.
    assert_eq!(local.terminal, b"\r\nuser@host:~$ ");
}

#[test]
fn bytes_split_anywhere_still_transfer() {
    for max_piece in [1, 7, 333, 5000] {
        let mut link = Link {
            max_piece,
            ..Link::whole()
        };
        let (local, _) = download(&mut link);
        assert_eq!(
            local.outcome,
            Some(Outcome::Completed { files: 5 }),
            "pieces of {max_piece}"
        );
        assert_same_files(&files(), &local.downloads);
        // Split before its third byte, a header's "**" is shown before it is known
        // (holding back every "*" would delay ordinary output).
        assert!(
            local.terminal == b"sz *\r\n\r\nuser@host:~$ "
                || local.terminal == b"sz *\r\n**\r\nuser@host:~$ ",
            "pieces of {max_piece}: {:?}",
            String::from_utf8_lossy(&local.terminal)
        );
    }
}

#[test]
fn damaged_data_is_sent_again_from_the_last_good_byte() {
    for nth in [1, 2, 3] {
        let mut link = Link {
            damage_remote_write: Some(nth),
            ..Link::whole()
        };
        let (local, _) = download(&mut link);
        assert!(link.damaged);
        assert_eq!(local.outcome, Some(Outcome::Completed { files: 5 }));
        assert_same_files(&files(), &local.downloads);
        // The receiver asked for a resend (ZRPOS) beyond the first file position.
        let zrpos_written = local
            .written
            .iter()
            .filter(|bytes| bytes.starts_with(b"**\x18B09"))
            .count();
        assert!(
            zrpos_written > files().len(),
            "a ZRPOS beyond the per-file ones"
        );
    }
}

#[test]
fn a_skipped_file_is_not_sent() {
    let mut local = Pane {
        decisions: VecDeque::from([
            IncomingDecision::ACCEPT,
            IncomingDecision::ACCEPT,
            IncomingDecision::ACCEPT,
            IncomingDecision::ACCEPT,
            IncomingDecision::Skip,
        ]),
        ..Pane::default()
    };
    let mut remote = Pane::sending(&files());
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    run(
        &mut local,
        &mut remote,
        Side::Local,
        start,
        &mut Link::whole(),
    );
    assert_eq!(local.outcome, Some(Outcome::Completed { files: 4 }));
    assert_eq!(remote.outcome, Some(Outcome::Completed { files: 4 }));
    assert!(local.downloads[&4].1.is_empty());
    assert!(
        local
            .events
            .contains(&InbandEvent::FileSkipped { index: 4 })
    );
    assert!(
        remote
            .events
            .contains(&InbandEvent::FileSkipped { index: 4 })
    );
    assert_same_files(
        &files()[..4],
        &local
            .downloads
            .range(..4)
            .map(|(k, v)| (*k, v.clone()))
            .collect(),
    );
}

/// Whether the terminal shows only text: no byte of a ZMODEM frame reached it.
fn assert_clean(terminal: &[u8], context: &str) {
    assert!(
        terminal
            .iter()
            .all(|&b| b == b'\r' || b == b'\n' || (0x20..0x7f).contains(&b)),
        "{context}: {} bytes reached the terminal: {:?}",
        terminal.len(),
        String::from_utf8_lossy(&terminal[..terminal.len().min(200)])
    );
}

fn cancelled_download(link: &mut Link) -> (Pane, Pane) {
    let mut local = Pane {
        cancel_after: Some(50_000),
        ..Pane::default()
    };
    let mut remote = Pane::sending(&files());
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    run(&mut local, &mut remote, Side::Local, start, link);
    (local, remote)
}

#[test]
fn cancelling_mid_transfer_aborts_the_remote_end_and_returns_the_terminal() {
    let (local, remote) = cancelled_download(&mut Link::whole());
    assert_eq!(local.outcome, Some(Outcome::Cancelled));
    assert_eq!(local.written.last().map(Vec::as_slice), Some(ZMODEM_CANCEL));
    assert_eq!(
        remote.outcome,
        Some(Outcome::Failed(InbandError::RemoteAborted))
    );
    assert!(local.session.is_none());
    assert_eq!(local.terminal, b"sz *\r\n\r\nuser@host:~$ ");
}

#[test]
fn data_still_in_flight_after_a_cancel_never_reaches_the_terminal() {
    for max_piece in [1, 700, 4096, 5000] {
        let mut link = Link {
            max_piece,
            ..Link::whole()
        };
        let (local, remote) = cancelled_download(&mut link);
        let context = format!("pieces of {max_piece}");
        assert_eq!(local.outcome, Some(Outcome::Cancelled), "{context}");
        assert_eq!(
            remote.outcome,
            Some(Outcome::Failed(InbandError::RemoteAborted)),
            "{context}"
        );
        // Nothing went out after the cancel.
        assert_eq!(
            local.written.last().map(Vec::as_slice),
            Some(ZMODEM_CANCEL),
            "{context}"
        );
        assert_clean(&local.terminal, &context);
        assert!(local.terminal.ends_with(PROMPT), "{context}");
        assert!(
            local.terminal.len() <= b"sz *\r\n**".len() + PROMPT.len(),
            "{context}"
        );
    }
}

#[test]
fn a_stopped_download_ends_on_a_quiet_line_without_the_remote_cancel() {
    // A remote end that is simply gone: the in-flight data is swallowed and the
    // session ends once nothing more arrives.
    let mut local = Pane {
        cancel_after: Some(50_000),
        ..Pane::default()
    };
    let mut remote = Pane::sending(&files());
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    let mut to_remote = local.receive(&start);
    let mut steps = 0;
    while local.session.as_ref().is_some_and(|s| !s.is_stopping()) {
        steps += 1;
        assert!(steps < 10_000);
        let reply = remote.receive(&to_remote);
        // Delivered in pieces, so part of it arrives after the cancel.
        to_remote = Vec::new();
        for piece in reply.chunks(1000) {
            to_remote.extend(local.receive(piece));
        }
    }
    let session = local.session.as_mut().expect("stopping");
    assert!(session.feed(&[0x2a, 0x18, 0x43, 0x0a, 0x00]).is_empty());
    let start = Instant::now();
    assert!(session.tick(start).is_empty());
    assert_eq!(
        session.tick(start + Duration::from_secs(1)),
        [InbandEvent::Finished {
            outcome: Outcome::Cancelled,
            leftover: Vec::new()
        }]
    );
    assert_clean(&local.terminal, "quiet end");
}

#[test]
fn a_remote_abort_mid_download_shows_only_what_follows_it() {
    // The remote `sz` stops by itself partway (its user pressed Ctrl+C).
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    for max_piece in [usize::MAX, 600] {
        let mut link = Link {
            max_piece,
            ..Link::whole()
        };
        let mut local = Pane::default();
        let mut remote = Pane {
            cancel_after: Some(60_000),
            ..Pane::sending(&files())
        };
        run(
            &mut local,
            &mut remote,
            Side::Local,
            start.clone(),
            &mut link,
        );
        assert_eq!(
            local.outcome,
            Some(Outcome::Failed(InbandError::RemoteAborted)),
            "pieces of {max_piece}"
        );
        assert_eq!(local.terminal, b"sz *\r\n\r\nuser@host:~$ ");
    }
}

/// A download whose pane received the `ZDATA` header and the first subpacket; the
/// returned read, taken from the line in one go, holds more data, then lrzsz's abort
/// and the shell prompt after the remote `sz` exited.
fn download_ending_in_one_read(local: Pane) -> (Pane, Vec<u8>) {
    let mut local = local;
    let mut remote = Pane::sending(&[("large.bin", content(200_003, 3))]);
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    let zrinit = local.receive(&start);
    let zfile = remote.receive(&zrinit);
    let zrpos = local.receive(&zfile);
    let data = remote.receive(&zrpos);
    assert!(data.len() > 4096, "the sender streams");
    assert!(local.receive(&data[..1500]).is_empty());
    let received: Vec<u64> = local
        .events
        .iter()
        .filter_map(|event| match event {
            InbandEvent::FileData { offset, .. } => Some(*offset),
            _ => None,
        })
        .collect();
    assert_eq!(received, [0], "the pane reads data subpackets");
    // The rest of the second subpacket and part of the third, as a read may hold.
    let mut chunk = data[1500..4000].to_vec();
    chunk.extend_from_slice(LRZSZ_CANIT);
    chunk.extend_from_slice(PROMPT);
    (local, chunk)
}

#[test]
fn a_local_failure_after_the_remote_abort_was_queued_still_ends_the_session() {
    // The batch: file data, then the session's Finished with the prompt as leftover.
    let (mut local, chunk) = download_ending_in_one_read(Pane::default());
    let session = local.session.as_mut().expect("downloading");
    let events = session.feed(&chunk);
    let first_data = events
        .iter()
        .position(|event| matches!(event, InbandEvent::FileData { .. }))
        .expect("file data in the batch");
    assert_eq!(
        events.last(),
        Some(&InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::RemoteAborted),
            leftover: PROMPT.to_vec(),
        })
    );
    // Writing that data fails: the session already finished, so the failure returns
    // and writes nothing, and of the unhandled events only the Finished survives.
    assert!(session.is_finished());
    assert!(session.fail_locally("disk full").is_empty());
    assert!(session.cancel().is_empty());
    let unhandled = events[first_data + 1..].to_vec();
    assert!(
        unhandled
            .iter()
            .any(|event| matches!(event, InbandEvent::Write(_) | InbandEvent::FileData { .. }))
    );
    // The remote end ended it: none of the queued writes is owed to it.
    assert_eq!(
        session.fail_locally_dropping("disk full", unhandled),
        [InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::RemoteAborted),
            leftover: PROMPT.to_vec(),
        }]
    );

    // A pane following the contract shows the prompt and is free for later output.
    let (mut local, chunk) = download_ending_in_one_read(Pane {
        fail_after: Some(2048),
        ..Pane::default()
    });
    assert!(local.receive(&chunk).is_empty(), "nothing written after");
    assert_eq!(
        local.outcome,
        Some(Outcome::Failed(InbandError::RemoteAborted))
    );
    assert!(local.session.is_none());
    assert_eq!(local.terminal, [b"sz *\r\n".as_slice(), PROMPT].concat());
    let finished = local
        .events
        .iter()
        .filter(|event| matches!(event, InbandEvent::Finished { .. }))
        .count();
    assert_eq!(finished, 1);
    local.receive(b"ls\r\n");
    assert!(local.terminal.ends_with(b"$ ls\r\n"));
}

#[test]
fn an_upload_whose_read_fails_after_rz_aborted_in_the_same_batch_still_ends() {
    let (mut session, events) =
        InbandSession::start(Detector::new().feed(&zrinit_from_rz()).handshake.unwrap());
    assert_eq!(events, [InbandEvent::ChooseUpload { directory: false }]);
    let offered = session.choose_upload(vec![OutgoingFile::file("big.bin", 100_000)]);
    assert!(matches!(&offered[..], [InbandEvent::Write(_)]));
    // One read: `rz` asks for the data, then reports a file error and exits.
    let mut read = hex_header(Header::with_position(kind::ZRPOS, 0));
    read.extend(hex_header(Header::new(kind::ZFERR)));
    read.extend_from_slice(PROMPT);
    let events = session.feed(&read);
    assert!(matches!(
        events.first(),
        Some(InbandEvent::ReadFile {
            index: 0,
            offset: 0,
            ..
        })
    ));
    // The line break after the header is the header's; the prompt is the leftover.
    let finished = InbandEvent::Finished {
        outcome: Outcome::Failed(InbandError::RemoteAborted),
        leftover: b"user@host:~$ ".to_vec(),
    };
    assert_eq!(events.last(), Some(&finished));
    // Reading the file fails: no new write, and only the Finished is handled.
    assert!(session.is_finished());
    assert!(session.fail_locally("permission denied").is_empty());
    assert_eq!(
        session.fail_locally_dropping("permission denied", events[1..].to_vec()),
        std::slice::from_ref(&finished)
    );
    assert_eq!(session.cancel_dropping(events[1..].to_vec()), [finished]);
    assert!(session.feed(b"ls\r\n").is_empty());
}

#[test]
fn a_local_failure_mid_download_cancels_and_keeps_protocol_bytes_off_the_terminal() {
    for max_piece in [usize::MAX, 1, 700, 4096] {
        let mut link = Link {
            max_piece,
            ..Link::whole()
        };
        let mut local = Pane {
            fail_after: Some(50_000),
            ..Pane::default()
        };
        let mut remote = Pane::sending(&files());
        let mut start = b"sz *\r\n".to_vec();
        start.extend(zrqinit());
        run(&mut local, &mut remote, Side::Local, start, &mut link);
        let context = format!("pieces of {max_piece}");
        assert_eq!(
            local.outcome,
            Some(Outcome::Failed(InbandError::Local("disk full".into()))),
            "{context}"
        );
        assert_eq!(
            local.written.last().map(Vec::as_slice),
            Some(ZMODEM_CANCEL),
            "{context}"
        );
        assert_clean(&local.terminal, &context);
        assert!(local.terminal.ends_with(PROMPT), "{context}");
    }
}

#[test]
fn cancelling_an_upload_swallows_the_receivers_answers() {
    for max_piece in [usize::MAX, 1, 500] {
        let mut local = Pane {
            cancel_after: Some(100_000),
            ..Pane::sending(&files())
        };
        let mut remote = Pane::default();
        let mut link = Link {
            max_piece,
            ..Link::whole()
        };
        run(&mut local, &mut remote, Side::Remote, zrqinit(), &mut link);
        let context = format!("pieces of {max_piece}");
        assert_eq!(local.outcome, Some(Outcome::Cancelled), "{context}");
        assert_eq!(
            remote.outcome,
            Some(Outcome::Failed(InbandError::RemoteAborted)),
            "{context}"
        );
        // Split before its third byte, the ZRINIT's "**" is shown before it is known.
        let shown = local
            .terminal
            .strip_prefix(b"**")
            .unwrap_or(&local.terminal);
        assert_eq!(shown, PROMPT, "{context}");
    }
}

#[test]
fn declining_the_save_location_cancels_the_remote_sender() {
    let mut local = Pane {
        decline_location: true,
        ..Pane::default()
    };
    let mut remote = Pane::sending(&files());
    run(
        &mut local,
        &mut remote,
        Side::Local,
        zrqinit(),
        &mut Link::whole(),
    );
    assert_eq!(local.outcome, Some(Outcome::Cancelled));
    // ZRINIT went out at once (so `sz` keeps waiting), the cancel right after it.
    assert_eq!(local.written.len(), 2);
    assert!(local.written[0].starts_with(b"**\x18B01"));
    assert_eq!(local.written[1], ZMODEM_CANCEL);
    assert_eq!(
        remote.outcome,
        Some(Outcome::Failed(InbandError::RemoteAborted))
    );
}

#[test]
fn a_silent_remote_end_is_asked_again_and_then_abandoned() {
    let scan = Detector::new().feed(&zrqinit());
    let (mut session, events) = InbandSession::start(scan.handshake.unwrap());
    assert_eq!(session.direction(), Direction::Download);
    assert!(events.contains(&InbandEvent::ChooseSaveLocation));
    session.confirm_save_location();
    let start = Instant::now();
    assert!(session.tick(start).is_empty());
    assert!(session.tick(start + Duration::from_secs(9)).is_empty());
    // ZMODEM's own 10 s retry repeats ZRINIT.
    let retry = session.tick(start + Duration::from_secs(10));
    assert!(matches!(&retry[..], [InbandEvent::Write(bytes)] if bytes.starts_with(b"**\x18B01")));
    let ended = session.tick(start + Duration::from_secs(30));
    assert_eq!(ended, [InbandEvent::Write(ZMODEM_CANCEL.to_vec())]);
    assert!(session.is_stopping());
    // The session finishes once the line stayed quiet after the cancel.
    assert!(
        session
            .tick(start + Duration::from_millis(30_500))
            .is_empty()
    );
    assert_eq!(
        session.tick(start + Duration::from_secs(31)),
        [InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::Timeout),
            leftover: Vec::new()
        }]
    );
    assert!(session.is_finished());
}

fn zrinit_from_rz() -> Vec<u8> {
    let mut remote = Pane::default();
    remote.receive(&zrqinit())
}

#[test]
fn a_cancel_sequence_queued_by_a_stopping_download_still_goes_out() {
    let scan = Detector::new().feed(&zrqinit());
    let (mut session, _) = InbandSession::start(scan.handshake.unwrap());
    let offer = session.confirm_save_location();
    assert!(offer.is_empty());
    let mut escaper = Escaper::new(false);
    let mut zfile = bin_header(Header::new(kind::ZFILE), Format::Bin32, &mut escaper);
    subpacket(
        &mut zfile,
        b"a.bin\x003000 0 0\x00",
        ZCRCW,
        true,
        &mut escaper,
    );
    assert!(matches!(
        &session.feed(&zfile)[..],
        [InbandEvent::IncomingFile(_)]
    ));
    assert!(matches!(
        &session.decide_incoming(IncomingDecision::ACCEPT)[..],
        [InbandEvent::Write(_)]
    ));
    // One read: a data subpacket, then a header that makes this end stop the transfer
    // (a request to run a command), so the session queues its cancel sequence.
    let mut read = bin_header(
        Header::with_position(kind::ZDATA, 0),
        Format::Bin32,
        &mut escaper,
    );
    subpacket(&mut read, &content(1000, 2), ZCRCW, true, &mut escaper);
    read.extend(hex_header(Header::new(kind::ZCOMMAND)));
    let events = session.feed(&read);
    assert!(matches!(
        events.first(),
        Some(InbandEvent::FileData { offset: 0, .. })
    ));
    let cancel = InbandEvent::Write(ZMODEM_CANCEL.to_vec());
    assert_eq!(events.last(), Some(&cancel));
    assert!(session.is_stopping());
    // Saving that data fails, or the user presses Stop: the session is already
    // stopping and writes nothing new, but the queued cancel sequence still goes out;
    // the ZACK before it does not.
    assert!(
        events[1..]
            .iter()
            .any(|event| matches!(event, InbandEvent::Write(bytes) if bytes.starts_with(b"**")))
    );
    assert_eq!(
        session.fail_locally_dropping("disk full", events[1..].to_vec()),
        std::slice::from_ref(&cancel)
    );
    assert_eq!(
        session.cancel_dropping(events[1..].to_vec()),
        std::slice::from_ref(&cancel)
    );
    // `sz` answers the cancel and exits.
    let mut exit = LRZSZ_CANIT.to_vec();
    exit.extend_from_slice(PROMPT);
    assert_eq!(
        session.feed(&exit),
        [InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::Protocol(
                "the remote end asked to run a command".into()
            )),
            leftover: PROMPT.to_vec()
        }]
    );
}

#[test]
fn a_download_this_end_stopped_keeps_its_cancel_after_the_remote_abort_finished_it() {
    let scan = Detector::new().feed(&zrqinit());
    let (mut session, _) = InbandSession::start(scan.handshake.unwrap());
    assert!(session.confirm_save_location().is_empty());
    let mut escaper = Escaper::new(false);
    let mut zfile = bin_header(Header::new(kind::ZFILE), Format::Bin32, &mut escaper);
    subpacket(
        &mut zfile,
        b"a.bin\x003000 0 0\x00",
        ZCRCW,
        true,
        &mut escaper,
    );
    assert!(matches!(
        &session.feed(&zfile)[..],
        [InbandEvent::IncomingFile(_)]
    ));
    assert!(matches!(
        &session.decide_incoming(IncomingDecision::ACCEPT)[..],
        [InbandEvent::Write(_)]
    ));
    // One read: a data subpacket, then a header that makes this end stop and queue
    // its cancel sequence.
    let mut read = bin_header(
        Header::with_position(kind::ZDATA, 0),
        Format::Bin32,
        &mut escaper,
    );
    subpacket(&mut read, &content(1000, 2), ZCRCW, true, &mut escaper);
    read.extend(hex_header(Header::new(kind::ZCOMMAND)));
    let mut unhandled = session.feed(&read);
    assert!(matches!(
        unhandled.first(),
        Some(InbandEvent::FileData { offset: 0, .. })
    ));
    let cancel = InbandEvent::Write(ZMODEM_CANCEL.to_vec());
    assert_eq!(unhandled.last(), Some(&cancel));
    assert!(session.is_stopping());
    // The next read holds the remote end's own cancel sequence and its prompt, which
    // finish the session, before the window handled the first batch.
    let mut exit = LRZSZ_CANIT.to_vec();
    exit.extend_from_slice(PROMPT);
    let finished = InbandEvent::Finished {
        outcome: Outcome::Failed(InbandError::Protocol(
            "the remote end asked to run a command".into(),
        )),
        leftover: PROMPT.to_vec(),
    };
    assert_eq!(session.feed(&exit), std::slice::from_ref(&finished));
    assert!(session.is_finished());
    unhandled.push(finished.clone());
    // This end began stopping first, so its queued cancel sequence is kept with the
    // Finished although the remote end's cancel sequence ended the session (see the
    // crate docs); the ZACK is dropped.
    let kept = [cancel, finished];
    assert_eq!(session.cancel_dropping(unhandled[1..].to_vec()), kept);
    assert_eq!(
        session.fail_locally_dropping("disk full", unhandled[1..].to_vec()),
        kept
    );
}

#[test]
fn a_stop_with_the_last_upload_batch_queued_still_sends_over_and_out() {
    let zrinit = zrinit_from_rz();
    let (mut session, _) = InbandSession::start(Detector::new().feed(&zrinit).handshake.unwrap());
    assert!(matches!(
        &session.choose_upload(vec![OutgoingFile::file("empty", 0)])[..],
        [InbandEvent::Write(_)]
    ));
    let read = session.feed(&hex_header(Header::with_position(kind::ZRPOS, 0)));
    let [InbandEvent::ReadFile { len, .. }] = read[..] else {
        panic!("a read request: {read:?}");
    };
    assert!(len > 0);
    assert!(
        session
            .supply(0, 0, &[])
            .iter()
            .any(|event| matches!(event, InbandEvent::Write(_)))
    );
    let closing = session.feed(&zrinit);
    assert!(closing.contains(&InbandEvent::FileCompleted { index: 0 }));
    // `rz` answers ZFIN: the session completes, its `OO` queued before its Finished.
    let events = session.feed(&hex_header(Header::new(kind::ZFIN)));
    let finished = InbandEvent::Finished {
        outcome: Outcome::Completed { files: 1 },
        leftover: Vec::new(),
    };
    assert_eq!(
        events,
        [InbandEvent::Write(b"OO".to_vec()), finished.clone()]
    );
    assert!(session.is_finished());
    assert_eq!(session.cancel_dropping(events.clone()), events);
}

#[test]
fn time_spent_choosing_files_does_not_time_out_while_rz_waits() {
    let zrinit = zrinit_from_rz();
    let (mut session, events) =
        InbandSession::start(Detector::new().feed(&zrinit).handshake.unwrap());
    assert_eq!(events, [InbandEvent::ChooseUpload { directory: false }]);
    let start = Instant::now();
    // `rz` repeats its ZRINIT every 10 s while it waits.
    for seconds in (0..=120).step_by(10) {
        assert!(session.feed(&zrinit).is_empty());
        assert!(
            session
                .tick(start + Duration::from_secs(seconds))
                .is_empty()
        );
    }
    let cancelled = session.cancel();
    assert_eq!(cancelled, [InbandEvent::Write(ZMODEM_CANCEL.to_vec())]);
    // `rz` answers the cancel and exits; its shell prints a prompt.
    let mut exit = LRZSZ_CANIT.to_vec();
    exit.extend_from_slice(PROMPT);
    assert_eq!(
        session.feed(&exit),
        [InbandEvent::Finished {
            outcome: Outcome::Cancelled,
            leftover: PROMPT.to_vec()
        }]
    );
}

#[test]
fn an_rz_that_gave_up_while_files_were_chosen_gets_no_frame() {
    let zrinit = zrinit_from_rz();
    // `rz` exits without a cancel: its shell's prompt ends the session at once.
    let (mut session, _) = InbandSession::start(Detector::new().feed(&zrinit).handshake.unwrap());
    let ended = session.feed(b"user@host:~$ ");
    assert_eq!(
        ended,
        [InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::RemoteAborted),
            leftover: b"user@host:~$ ".to_vec()
        }]
    );
    assert!(
        session
            .choose_upload(vec![OutgoingFile::file("a", 1)])
            .is_empty()
    );
    // `rz` stops repeating ZRINIT and nothing else arrives: the wait ends.
    let (mut session, _) = InbandSession::start(Detector::new().feed(&zrinit).handshake.unwrap());
    let start = Instant::now();
    assert!(session.tick(start).is_empty());
    assert!(session.tick(start + Duration::from_secs(20)).is_empty());
    assert_eq!(
        session.tick(start + Duration::from_secs(30)),
        [InbandEvent::Write(ZMODEM_CANCEL.to_vec())]
    );
    assert!(
        session
            .tick(start + Duration::from_secs(31))
            .iter()
            .any(|event| matches!(
                event,
                InbandEvent::Finished {
                    outcome: Outcome::Failed(InbandError::Timeout),
                    ..
                }
            ))
    );
}

#[test]
fn a_sender_that_gave_up_while_the_user_decided_is_cancelled_and_drained() {
    let start = zrqinit();
    let mut remote = Pane::sending(&files());
    // The remote `sz` sends ZFILE after our ZRINIT; the user has not answered yet.
    let (mut session, events) =
        InbandSession::start(Detector::new().feed(&start).handshake.unwrap());
    let zrinit = events
        .iter()
        .find_map(|event| match event {
            InbandEvent::Write(bytes) => Some(bytes.clone()),
            _ => None,
        })
        .expect("ZRINIT");
    let zfile = remote.receive(&zrinit);
    assert!(!zfile.is_empty());
    assert!(session.feed(&zfile).is_empty());
    assert!(
        session
            .confirm_save_location()
            .iter()
            .any(|event| matches!(event, InbandEvent::IncomingFile(_)))
    );
    // `sz` gives up and its shell prints a prompt: the session waits for a header.
    assert!(session.feed(PROMPT).is_empty());
    let at = Instant::now();
    assert!(session.tick(at).is_empty());
    assert!(session.tick(at + Duration::from_millis(1900)).is_empty());
    assert!(!session.is_stopping());
    // None came: the remote end is cancelled, should it still run.
    assert_eq!(
        session.tick(at + Duration::from_secs(2)),
        [InbandEvent::Write(ZMODEM_CANCEL.to_vec())]
    );
    assert!(session.is_stopping());
    assert!(session.decide_incoming(IncomingDecision::ACCEPT).is_empty());
    // The line stays quiet: the prompt reaches the terminal.
    assert!(session.tick(at + Duration::from_millis(2500)).is_empty());
    assert_eq!(
        session.tick(at + Duration::from_secs(3)),
        [InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::RemoteAborted),
            leftover: PROMPT.to_vec()
        }]
    );
}

/// Hands `bytes` to `pane` in the link's pieces; returns what the pane writes back.
fn deliver(pane: &mut Pane, bytes: &[u8], link: &mut Link) -> Vec<u8> {
    let mut out = Vec::new();
    for piece in link.pieces(bytes) {
        out.extend(pane.receive(&piece));
    }
    out
}

/// A download whose save location the user has not chosen yet; returns the panes and
/// the remote `sz`'s first ZFILE frame (not yet delivered).
fn download_waiting_on_the_user(link: &mut Link) -> (Pane, Pane, Vec<u8>) {
    let mut local = Pane {
        hold_location: true,
        ..Pane::default()
    };
    let mut remote = Pane::sending(&files());
    let mut start = b"sz *\r\n".to_vec();
    start.extend(zrqinit());
    let zrinit = deliver(&mut local, &start, link);
    assert!(local.location_pending);
    assert!(zrinit.starts_with(b"**\x18B01"));
    let zfile = remote.receive(&zrinit);
    assert!(zfile.starts_with(b"*\x18C\x04"), "a 32-bit binary ZFILE");
    (local, remote, zfile)
}

fn split_links() -> impl Iterator<Item = (usize, Link)> {
    [usize::MAX, 1, 7, 333].into_iter().map(|max_piece| {
        (
            max_piece,
            Link {
                max_piece,
                ..Link::whole()
            },
        )
    })
}

/// What the terminal shows of a download that started with `sz *`: split before its
/// third byte, the ZRQINIT's "**" is shown before it is known.
fn assert_terminal_after_sz(terminal: &[u8], context: &str) {
    assert!(
        terminal == [b"sz *\r\n".as_slice(), PROMPT].concat()
            || terminal == [b"sz *\r\n**".as_slice(), PROMPT].concat(),
        "{context}: {:?}",
        String::from_utf8_lossy(terminal)
    );
}

#[test]
fn sz_naming_the_file_before_zfile_does_not_end_the_download() {
    for (max_piece, mut link) in split_links() {
        let context = format!("pieces of {max_piece}");
        let (mut local, mut remote, zfile) = download_waiting_on_the_user(&mut link);
        // `sz -v` writes the name on stderr, apart from the ZFILE on stdout.
        assert!(deliver(&mut local, b"Sending: empty.txt\r\n", &mut link).is_empty());
        assert!(deliver(&mut local, &zfile, &mut link).is_empty());
        // Time passes while the user chooses: the session goes on.
        let at = Instant::now();
        for seconds in [0, 2, 5, 40] {
            assert!(
                local.tick(at + Duration::from_secs(seconds)).is_empty(),
                "{context}"
            );
        }
        assert!(local.outcome.is_none(), "{context}");
        assert!(
            local.session.as_ref().is_some_and(|s| !s.is_stopping()),
            "{context}"
        );
        let zrpos = local.confirm_location();
        assert!(zrpos.starts_with(b"**\x18B09"), "{context}");
        run(&mut local, &mut remote, Side::Remote, zrpos, &mut link);
        assert_eq!(
            local.outcome,
            Some(Outcome::Completed { files: 5 }),
            "{context}"
        );
        assert_eq!(
            remote.outcome,
            Some(Outcome::Completed { files: 5 }),
            "{context}"
        );
        assert_same_files(&files(), &local.downloads);
        assert!(
            !local.written.iter().any(|bytes| bytes == ZMODEM_CANCEL),
            "{context}"
        );
        assert_terminal_after_sz(&local.terminal, &context);
    }
}

#[test]
fn an_sz_gone_while_the_user_chooses_is_cancelled_and_its_prompt_shown() {
    for (max_piece, mut link) in split_links() {
        let context = format!("pieces of {max_piece}");
        let (mut local, _, zfile) = download_waiting_on_the_user(&mut link);
        assert!(deliver(&mut local, &zfile, &mut link).is_empty());
        // `sz` gave up (no cancel of its own) and the shell prints a prompt.
        assert!(deliver(&mut local, PROMPT, &mut link).is_empty());
        assert!(local.outcome.is_none(), "{context}");
        let at = Instant::now();
        assert!(local.tick(at).is_empty(), "{context}");
        assert!(
            local.tick(at + Duration::from_secs(1)).is_empty(),
            "{context}"
        );
        assert_eq!(
            local.tick(at + Duration::from_secs(2)),
            ZMODEM_CANCEL,
            "{context}"
        );
        assert!(local.outcome.is_none(), "{context}");
        // The user's late answer is moot.
        assert!(local.confirm_location().is_empty(), "{context}");
        assert!(
            local.tick(at + Duration::from_secs(3)).is_empty(),
            "{context}"
        );
        assert_eq!(
            local.outcome,
            Some(Outcome::Failed(InbandError::RemoteAborted)),
            "{context}"
        );
        assert_clean(&local.terminal, &context);
        assert_terminal_after_sz(&local.terminal, &context);
    }
}

#[test]
fn a_zfile_damaged_while_the_user_chooses_ends_with_a_cancel_and_no_protocol_bytes() {
    for (max_piece, mut link) in split_links() {
        let context = format!("pieces of {max_piece}");
        let (mut local, mut remote, mut zfile) = download_waiting_on_the_user(&mut link);
        // The header's check value no longer matches; its subpacket (the file name and
        // size) reads like text.
        zfile[5] ^= 0x01;
        assert!(deliver(&mut local, &zfile, &mut link).is_empty());
        assert!(local.outcome.is_none(), "{context}");
        let at = Instant::now();
        assert!(local.tick(at).is_empty(), "{context}");
        let cancel = local.tick(at + Duration::from_secs(2));
        assert_eq!(cancel, ZMODEM_CANCEL, "{context}");
        // The cancel reaches the waiting `sz`, which aborts and exits like lrzsz.
        let mut back = remote.receive(&cancel);
        assert!(
            matches!(remote.outcome, Some(Outcome::Failed(_)))
                || remote.session.as_ref().is_some_and(|s| s.is_stopping()),
            "{context}"
        );
        back.extend_from_slice(LRZSZ_CANIT);
        back.extend_from_slice(PROMPT);
        assert!(
            deliver(&mut local, &back, &mut link).is_empty(),
            "{context}"
        );
        assert_eq!(
            local.outcome,
            Some(Outcome::Failed(InbandError::RemoteAborted)),
            "{context}"
        );
        assert_clean(&local.terminal, &context);
        assert_terminal_after_sz(&local.terminal, &context);
    }
}

/// A download whose offer is shown but not yet answered when `text` arrives; returns
/// the panes and the remote `sz`'s ZFILE frame (as it would send it again).
fn offer_shown_then_text(link: &mut Link, text: &[u8]) -> (Pane, Pane, Vec<u8>) {
    let (mut local, remote, zfile) = download_waiting_on_the_user(link);
    local.hold_decision = true;
    assert!(deliver(&mut local, &zfile, link).is_empty());
    assert!(local.confirm_location().is_empty());
    assert!(local.decision_pending, "the offer is shown");
    assert!(deliver(&mut local, text, link).is_empty());
    (local, remote, zfile)
}

#[test]
fn an_answer_while_text_waits_for_a_header_writes_nothing_but_the_cancel() {
    for decision in [IncomingDecision::ACCEPT, IncomingDecision::Skip] {
        for (max_piece, mut link) in split_links() {
            let context = format!("{decision:?}, pieces of {max_piece}");
            let (mut local, _, _) = offer_shown_then_text(&mut link, PROMPT);
            let written = local.written.len();
            let at = Instant::now();
            assert!(local.tick(at).is_empty(), "{context}");
            assert!(
                local.tick(at + Duration::from_secs(1)).is_empty(),
                "{context}"
            );
            // The user answers within the wait: the remote `sz` may be gone, so the
            // answer is held and nothing reaches the shell's line.
            assert!(local.decide(decision.clone()).is_empty(), "{context}");
            assert!(
                local.tick(at + Duration::from_millis(1900)).is_empty(),
                "{context}"
            );
            assert_eq!(local.written.len(), written, "{context}");
            // No header came: the answer is dropped and the remote end cancelled.
            assert_eq!(
                local.tick(at + Duration::from_secs(2)),
                ZMODEM_CANCEL,
                "{context}"
            );
            assert!(
                local.tick(at + Duration::from_secs(3)).is_empty(),
                "{context}"
            );
            assert_eq!(
                local.outcome,
                Some(Outcome::Failed(InbandError::RemoteAborted)),
                "{context}"
            );
            assert_eq!(
                local.written[written..],
                [ZMODEM_CANCEL.to_vec()],
                "{context}"
            );
            assert!(
                !local
                    .events
                    .iter()
                    .any(|event| matches!(event, InbandEvent::FileSkipped { .. })),
                "{context}"
            );
            assert_clean(&local.terminal, &context);
            assert_terminal_after_sz(&local.terminal, &context);
        }
    }
}

#[test]
fn an_answer_held_for_a_header_answers_the_repeated_zfile_once() {
    let answers = [
        (
            IncomingDecision::ACCEPT,
            Header::with_position(kind::ZRPOS, 0),
        ),
        (IncomingDecision::Skip, Header::new(kind::ZSKIP)),
    ];
    for (decision, answer) in answers {
        for (max_piece, mut link) in split_links() {
            let context = format!("{decision:?}, pieces of {max_piece}");
            let (mut local, mut remote, zfile) =
                offer_shown_then_text(&mut link, b"Sending: empty.txt\r\n");
            let written = local.written.len();
            let at = Instant::now();
            assert!(local.tick(at).is_empty(), "{context}");
            assert!(local.decide(decision.clone()).is_empty(), "{context}");
            assert!(
                local.tick(at + Duration::from_secs(1)).is_empty(),
                "{context}"
            );
            assert_eq!(local.written.len(), written, "{context}");
            // `sz` heard nothing and sends its ZFILE again: the held answer goes out,
            // once.
            let reply = deliver(&mut local, &zfile, &mut link);
            assert_eq!(reply, hex_header(answer), "{context}");
            // A header came: the wait for one is over.
            assert!(
                local.tick(at + Duration::from_secs(5)).is_empty(),
                "{context}"
            );
            run(&mut local, &mut remote, Side::Remote, reply, &mut link);
            let sent = files();
            let expected = if decision == IncomingDecision::Skip {
                assert!(
                    local
                        .events
                        .contains(&InbandEvent::FileSkipped { index: 0 }),
                    "{context}"
                );
                &sent[1..]
            } else {
                &sent[..]
            };
            let files_done = expected.len();
            assert_eq!(
                local.outcome,
                Some(Outcome::Completed { files: files_done }),
                "{context}"
            );
            assert_eq!(
                remote.outcome,
                Some(Outcome::Completed { files: files_done }),
                "{context}"
            );
            let skipped = sent.len() - files_done;
            assert_same_files(
                expected,
                &local
                    .downloads
                    .range(skipped..)
                    .map(|(k, v)| (*k, v.clone()))
                    .collect(),
            );
            assert!(
                !local.written.iter().any(|bytes| bytes == ZMODEM_CANCEL),
                "{context}"
            );
            assert_terminal_after_sz(&local.terminal, &context);
        }
    }
}

#[test]
fn a_receiver_with_a_small_buffer_gets_acknowledged_blocks_with_crc16() {
    let mut local = Pane::sending(&files());
    let mut remote = Pane::default();
    // The remote receiver is running; its first ZRINIT is replaced by one asking for
    // 2 KiB blocks, half duplex and 16-bit checks (an old `rz`).
    let _ = remote.receive(&zrqinit());
    let old_rz = hex_header(Header {
        kind: kind::ZRINIT,
        data: [0x00, 0x08, 0, 0],
    });
    run(
        &mut local,
        &mut remote,
        Side::Local,
        old_rz,
        &mut Link::whole(),
    );
    assert_eq!(local.outcome, Some(Outcome::Completed { files: 5 }));
    assert_same_files(&files(), &remote.downloads);
    // The first file went out with CRC-16 headers and ZCRCW-ended blocks.
    let first = &local.written[0];
    assert!(first.starts_with(b"*\x18A"), "a 16-bit binary ZFILE");
    assert!(
        local
            .written
            .iter()
            .any(|bytes| bytes.windows(2).any(|w| w == b"\x18k")),
        "a ZCRCW block"
    );
}
