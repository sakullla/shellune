//! ZMODEM sender and receiver state machines run against each other: one plays the
//! pane, the other the remote `sz`/`rz`. Bytes travel through a link that can split
//! and damage them; the files must arrive with the same content hash.

mod common;

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use common::Pane;

use sha2::{Digest, Sha256};
use shellune_inband::zmodem::frame::{Header, hex_header, kind};
use shellune_inband::{
    Detector, Direction, InbandError, InbandEvent, InbandSession, IncomingDecision, Outcome,
    ZMODEM_CANCEL,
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

/// Runs both ends until nothing is left to deliver. `start` goes to `first`. Once the
/// remote session finishes, its shell prints a prompt.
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
        if !prompted && remote.outcome.is_some() {
            prompted = true;
            queue.push_back((Side::Local, b"\r\nuser@host:~$ ".to_vec()));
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

#[test]
fn cancelling_mid_transfer_aborts_the_remote_end_and_returns_the_terminal() {
    let mut local = Pane {
        cancel_after: Some(50_000),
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
    assert_eq!(local.outcome, Some(Outcome::Cancelled));
    assert_eq!(local.written.last().map(Vec::as_slice), Some(ZMODEM_CANCEL));
    assert_eq!(
        remote.outcome,
        Some(Outcome::Failed(InbandError::RemoteAborted))
    );
    assert!(local.session.is_none());
    assert!(local.terminal.ends_with(b"user@host:~$ "));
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
    assert_eq!(ended[0], InbandEvent::Write(ZMODEM_CANCEL.to_vec()));
    assert_eq!(
        ended[1],
        InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::Timeout),
            leftover: Vec::new()
        }
    );
    assert!(session.is_finished());
}

#[test]
fn time_spent_choosing_files_does_not_time_out() {
    let zrinit = {
        let mut remote = Pane::default();
        remote.receive(&zrqinit())
    };
    let (mut session, events) =
        InbandSession::start(Detector::new().feed(&zrinit).handshake.unwrap());
    assert_eq!(events, [InbandEvent::ChooseUpload { directory: false }]);
    let start = Instant::now();
    for seconds in [0, 40, 80, 120] {
        assert!(
            session
                .tick(start + Duration::from_secs(seconds))
                .is_empty()
        );
    }
    let cancelled = session.cancel();
    assert_eq!(cancelled[0], InbandEvent::Write(ZMODEM_CANCEL.to_vec()));
    assert!(matches!(
        cancelled[1],
        InbandEvent::Finished {
            outcome: Outcome::Cancelled,
            ..
        }
    ));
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
