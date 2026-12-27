//! ZMODEM sender and receiver state machines run against each other: one plays the
//! pane, the other the remote `sz`/`rz`. Bytes travel through a link that can split
//! and damage them; the files must arrive with the same content hash.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use crate::common::Pane;

use sha2::{Digest, Sha256};
use shellune_inband::zmodem::frame::{Header, hex_header, kind};
use shellune_inband::{
    Detector, Direction, InbandError, InbandEvent, InbandSession, Outcome, ZMODEM_CANCEL,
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
