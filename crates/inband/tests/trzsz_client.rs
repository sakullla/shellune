//! The trzsz client against an in-process stand-in for the remote `trz`/`tsz`, which
//! follows the trzsz protocol line by line on its own thread.

mod common;

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use common::Pane;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use shellune_inband::trzsz::{decode, encode};
use shellune_inband::{
    Detector, Direction, InbandError, InbandEvent, InbandSession, IncomingDecision, Outcome,
    OutgoingFile, Protocol,
};

/// The remote end of the terminal: what the stand-in prints reaches the pane, what the
/// pane writes reaches the stand-in.
struct Remote {
    rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
    buf: Vec<u8>,
    windows: bool,
}

impl Remote {
    fn print(&self, text: impl AsRef<[u8]>) {
        let _ = self.tx.send(text.as_ref().to_vec());
    }

    /// One protocol line; the terminal turns LF into CR LF.
    fn send(&self, kind: &str, value: impl std::fmt::Display) {
        let newline = if self.windows { "!\r\n" } else { "\r\n" };
        self.print(format!("#{kind}:{value}{newline}"));
    }

    /// The next line from the pane; `Err` carries a `#fail:` message.
    fn expect(&mut self, kind: &str) -> Result<String, String> {
        loop {
            if let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=end).collect();
                let line = String::from_utf8(line).expect("lines are text");
                if self.windows {
                    assert!(line.ends_with("!\n"), "a Windows line ending: {line:?}");
                } else {
                    assert!(line.ends_with('\n') && !line.ends_with("!\n"), "{line:?}");
                }
                let line = line.trim_end_matches(['\n', '!']);
                let (found, value) = line
                    .strip_prefix('#')
                    .and_then(|line| line.split_once(':'))
                    .unwrap_or_else(|| panic!("not a protocol line: {line:?}"));
                if found.eq_ignore_ascii_case("fail") {
                    return Err(decode_text(value));
                }
                assert_eq!(found, kind, "the pane sent #{found} instead of #{kind}");
                return Ok(value.to_owned());
            }
            match self.rx.recv_timeout(Duration::from_secs(10)) {
                Ok(bytes) => self.buf.extend(bytes),
                Err(_) => panic!("the pane stopped answering (waiting for #{kind})"),
            }
        }
    }

    fn magic(&self, mode: char) {
        let id = if self.windows {
            "5555555555510"
        } else {
            "0013253960000"
        };
        self.print(format!("\x1b7\x07::TRZSZ:TRANSFER:{mode}:1.1.6:{id}\r\n"));
    }

    /// Reads the action and sends the configuration; false when the pane declined.
    fn agree(&mut self, directory: bool) -> Result<bool, String> {
        let action: Value =
            serde_json::from_slice(&decode(&self.expect("ACT")?, 4096).unwrap()).unwrap();
        assert_eq!(action["protocol"], json!(2));
        assert_eq!(action["binary"], json!(false));
        assert_eq!(action["support_dir"], json!(true));
        if action["confirm"] != json!(true) {
            self.print("\x1b8\x1b[0JCancelled\r\nuser@host:~$ ");
            return Ok(false);
        }
        let config = json!({
            "lang": "go",
            "quiet": false,
            "binary": false,
            "directory": directory,
            "overwrite": false,
            "timeout": 20,
            "newline": if self.windows { "!\n" } else { "\n" },
            "protocol": 2,
            "max_buf_size": 10 * 1024 * 1024,
        });
        self.send("CFG", encode(config.to_string().as_bytes()));
        Ok(true)
    }

    fn exit(&mut self) -> Result<String, String> {
        let message = decode_text(&self.expect("EXIT")?);
        self.print(format!("\x1b8\x1b[0J{message}\r\nuser@host:~$ "));
        Ok(message)
    }
}

fn decode_text(value: &str) -> String {
    String::from_utf8(decode(value, 1 << 20).unwrap()).unwrap()
}

type Entry = (Vec<String>, bool, Vec<u8>);

/// The remote `trz` (`trz -d` with `directory`): returns what it saved.
fn trz(remote: &mut Remote, directory: bool) -> Result<Vec<Entry>, String> {
    remote.magic(if directory { 'D' } else { 'R' });
    if !remote.agree(directory)? {
        return Ok(Vec::new());
    }
    let count: usize = remote.expect("NUM")?.parse().unwrap();
    remote.send("SUCC", count);
    let mut saved = Vec::new();
    for _ in 0..count {
        let name = decode_text(&remote.expect("NAME")?);
        let (path, is_dir) = if directory {
            let entry: Value = serde_json::from_str(&name).unwrap();
            let path = entry["path_name"]
                .as_array()
                .unwrap()
                .iter()
                .map(|part| part.as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            (path, entry["is_dir"].as_bool().unwrap())
        } else {
            (vec![name], false)
        };
        remote.send("SUCC", encode(path[0].as_bytes()));
        if is_dir {
            saved.push((path, true, Vec::new()));
            continue;
        }
        let size: usize = remote.expect("SIZE")?.parse().unwrap();
        remote.send("SUCC", size);
        let mut content = Vec::new();
        while content.len() < size {
            let chunk = decode(&remote.expect("DATA")?, size - content.len()).unwrap();
            remote.send("SUCC", chunk.len());
            content.extend(chunk);
        }
        let digest = decode(&remote.expect("MD5")?, 16).unwrap();
        assert_eq!(digest, Md5::digest(&content).to_vec());
        remote.send("SUCC", encode(&digest));
        saved.push((path, false, content));
    }
    remote.exit()?;
    Ok(saved)
}

#[derive(Clone, Copy, Default)]
struct TszOptions {
    directory: bool,
    damage_md5: bool,
    fail_after_num: bool,
}

/// The remote `tsz`: sends `entries` (path, is_dir, content) in chunks of 3000 bytes.
fn tsz(remote: &mut Remote, entries: &[Entry], options: TszOptions) -> Result<Vec<String>, String> {
    remote.magic('S');
    if !remote.agree(options.directory)? {
        return Ok(Vec::new());
    }
    remote.send("NUM", entries.len());
    assert_eq!(remote.expect("SUCC")?, entries.len().to_string());
    if options.fail_after_num {
        remote.send("FAIL", encode(b"No space left on device"));
        return Err("failed on purpose".into());
    }
    let mut names = Vec::new();
    for (path, is_dir, content) in entries {
        let name = if options.directory {
            json!({"path_id": 0, "path_name": path, "is_dir": is_dir}).to_string()
        } else {
            path[0].clone()
        };
        remote.send("NAME", encode(name.as_bytes()));
        names.push(decode_text(&remote.expect("SUCC")?));
        if *is_dir {
            continue;
        }
        remote.send("SIZE", content.len());
        assert_eq!(remote.expect("SUCC")?, content.len().to_string());
        for chunk in content.chunks(3000) {
            remote.send("DATA", encode(chunk));
            assert_eq!(remote.expect("SUCC")?, chunk.len().to_string());
        }
        let mut digest = Md5::digest(content).to_vec();
        if options.damage_md5 {
            digest[0] ^= 1;
        }
        remote.send("MD5", encode(&digest));
        assert_eq!(decode(&remote.expect("SUCC")?, 16).unwrap(), digest);
    }
    remote.exit()?;
    Ok(names)
}

/// Runs the pane against a remote stand-in until the stand-in exits.
fn run<T: Send + 'static>(
    mut pane: Pane,
    windows: bool,
    remote_program: impl FnOnce(&mut Remote) -> T + Send + 'static,
) -> (Pane, T) {
    let (to_pane, from_remote) = mpsc::channel();
    let (to_remote, from_pane) = mpsc::channel();
    let remote = thread::spawn(move || {
        let mut remote = Remote {
            rx: from_pane,
            tx: to_pane,
            buf: Vec::new(),
            windows,
        };
        remote_program(&mut remote)
    });
    loop {
        match from_remote.recv_timeout(Duration::from_secs(10)) {
            Ok(bytes) => {
                let reply = pane.receive(&bytes);
                if !reply.is_empty() {
                    let _ = to_remote.send(reply);
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => panic!("the remote stand-in stalled"),
        }
    }
    (pane, remote.join().expect("the remote stand-in"))
}

fn content(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(17).wrapping_add(seed) ^ (i >> 9) as u8)
        .collect()
}

fn upload_files() -> Vec<(OutgoingFile, Vec<u8>)> {
    vec![
        (OutgoingFile::file("notes.txt", 11), b"hello trzsz".to_vec()),
        (OutgoingFile::file("empty", 0), Vec::new()),
        (OutgoingFile::file("big.bin", 150_001), content(150_001, 7)),
    ]
}

fn entry(path: &[&str], is_dir: bool, content: Vec<u8>) -> Entry {
    (
        path.iter().map(|p| p.to_string()).collect(),
        is_dir,
        content,
    )
}

#[test]
fn files_upload_to_a_remote_trz() {
    let pane = Pane {
        uploads: upload_files(),
        ..Pane::default()
    };
    let (pane, saved) = run(pane, false, |remote| trz(remote, false));
    let saved = saved.expect("trz succeeded");
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 3 }));
    assert_eq!(saved.len(), 3);
    for ((file, content), (path, is_dir, got)) in upload_files().iter().zip(&saved) {
        assert_eq!(path, &file.path);
        assert!(!is_dir);
        assert_eq!(Md5::digest(got), Md5::digest(content));
    }
    // The magic line's prefix, then only the remote program's closing text.
    assert_eq!(
        String::from_utf8_lossy(&pane.terminal),
        "\x1b7\x07\x1b8\x1b[0JSaved 3 files/directories\r\n- notes.txt\r\n- empty\r\n- big.bin\r\nuser@host:~$ "
    );
    assert!(pane.events.contains(&InbandEvent::Progress {
        index: 2,
        transferred: 150_001,
        total: Some(150_001)
    }));
}

#[test]
fn a_directory_uploads_to_trz_d() {
    let dir = |path: &[&str], id| OutgoingFile {
        path: path.iter().map(|p| p.to_string()).collect(),
        is_dir: true,
        size: 0,
        modified: None,
        path_id: id,
    };
    let file = |path: &[&str], content: Vec<u8>| {
        (
            OutgoingFile {
                path: path.iter().map(|p| p.to_string()).collect(),
                is_dir: false,
                size: content.len() as u64,
                modified: None,
                path_id: 0,
            },
            content,
        )
    };
    let uploads = vec![
        (dir(&["project"], 0), Vec::new()),
        file(&["project", "a.txt"], b"alpha".to_vec()),
        (dir(&["project", "src"], 0), Vec::new()),
        file(&["project", "src", "main.rs"], content(70_000, 3)),
        file(&["project", "src", "empty.rs"], Vec::new()),
    ];
    let pane = Pane {
        uploads: uploads.clone(),
        ..Pane::default()
    };
    let (pane, saved) = run(pane, false, |remote| trz(remote, true));
    let saved = saved.expect("trz -d succeeded");
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 5 }));
    assert!(
        pane.events
            .contains(&InbandEvent::ChooseUpload { directory: true })
    );
    let expected: Vec<Entry> = uploads
        .into_iter()
        .map(|(file, content)| (file.path, file.is_dir, content))
        .collect();
    assert_eq!(saved, expected);
}

#[test]
fn a_directory_offered_to_plain_trz_is_skipped() {
    let mut uploads = upload_files();
    uploads.insert(
        0,
        (
            OutgoingFile {
                path: vec!["folder".into()],
                is_dir: true,
                size: 0,
                modified: None,
                path_id: 0,
            },
            Vec::new(),
        ),
    );
    let pane = Pane {
        uploads,
        ..Pane::default()
    };
    let (pane, saved) = run(pane, false, |remote| trz(remote, false));
    assert_eq!(saved.unwrap().len(), 3);
    assert!(pane.events.contains(&InbandEvent::FileSkipped { index: 0 }));
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 3 }));
}

#[test]
fn declining_the_file_choice_tells_trz_to_stop() {
    let (pane, saved) = run(Pane::default(), false, |remote| trz(remote, false));
    assert_eq!(saved.unwrap(), Vec::new());
    assert_eq!(pane.outcome, Some(Outcome::Cancelled));
    assert!(pane.terminal.ends_with(b"Cancelled\r\nuser@host:~$ "));
}

#[test]
fn files_download_from_a_remote_tsz() {
    let entries = vec![
        entry(&["report.pdf"], false, content(10_001, 1)),
        entry(&["empty.log"], false, Vec::new()),
        entry(&["../../etc/passwd"], false, b"root:x:0:0".to_vec()),
    ];
    let sent = entries.clone();
    let (pane, names) = run(Pane::default(), false, move |remote| {
        tsz(remote, &sent, TszOptions::default())
    });
    assert_eq!(names.unwrap(), ["report.pdf", "empty.log", "passwd"]);
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 3 }));
    let received: Vec<Entry> = pane
        .downloads
        .values()
        .map(|(path, content)| (path.clone(), false, content.clone()))
        .collect();
    assert_eq!(received[0], entries[0]);
    assert_eq!(received[1], entries[1]);
    // A name that climbs out of the save location is reduced to its file name.
    assert_eq!(received[2].0, ["passwd"]);
    assert!(pane.terminal.ends_with(b"\r\nuser@host:~$ "));
}

#[test]
fn a_directory_downloads_from_tsz_d() {
    let entries = vec![
        entry(&["logs"], true, Vec::new()),
        entry(&["logs", "a.log"], false, content(7000, 9)),
        entry(&["logs", "old"], true, Vec::new()),
        entry(&["logs", "old", "b.log"], false, b"b".to_vec()),
    ];
    let sent = entries.clone();
    let (pane, names) = run(Pane::default(), false, move |remote| {
        tsz(
            remote,
            &sent,
            TszOptions {
                directory: true,
                ..TszOptions::default()
            },
        )
    });
    assert_eq!(names.unwrap(), ["logs"; 4]);
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 4 }));
    let offered: Vec<(Vec<String>, bool)> = pane
        .events
        .iter()
        .filter_map(|event| match event {
            InbandEvent::IncomingFile(file) => Some((file.path.clone(), file.is_dir)),
            _ => None,
        })
        .collect();
    assert_eq!(
        offered,
        entries
            .iter()
            .map(|(path, is_dir, _)| (path.clone(), *is_dir))
            .collect::<Vec<_>>()
    );
    assert_eq!(pane.downloads[&1].1, entries[1].2);
    assert_eq!(pane.downloads[&3].1, b"b");
}

#[test]
fn a_skipped_download_is_received_but_not_saved() {
    let entries = vec![
        entry(&["keep"], false, b"keep".to_vec()),
        entry(&["skip"], false, content(9000, 2)),
    ];
    let pane = Pane {
        decisions: [IncomingDecision::ACCEPT, IncomingDecision::Skip].into(),
        ..Pane::default()
    };
    let sent = entries.clone();
    let (pane, names) = run(pane, false, move |remote| {
        tsz(remote, &sent, TszOptions::default())
    });
    assert!(names.is_ok());
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 1 }));
    assert!(pane.downloads[&1].1.is_empty());
    assert!(pane.events.contains(&InbandEvent::FileSkipped { index: 1 }));
}

#[test]
fn cancelling_a_download_stops_tsz() {
    let entries = vec![entry(&["big"], false, content(200_000, 4))];
    let pane = Pane {
        cancel_after: Some(30_000),
        ..Pane::default()
    };
    let sent = entries.clone();
    let (pane, result) = run(pane, false, move |remote| {
        tsz(remote, &sent, TszOptions::default())
    });
    assert_eq!(result, Err("Stopped".to_owned()));
    assert_eq!(pane.outcome, Some(Outcome::Cancelled));
    let received = pane.downloads[&0].1.len();
    assert!((30_000..200_000).contains(&received));
}

#[test]
fn a_remote_failure_ends_the_transfer_with_its_message() {
    let entries = vec![entry(&["a"], false, b"a".to_vec())];
    let (pane, _) = run(Pane::default(), false, move |remote| {
        tsz(
            remote,
            &entries,
            TszOptions {
                fail_after_num: true,
                ..TszOptions::default()
            },
        )
    });
    assert_eq!(
        pane.outcome,
        Some(Outcome::Failed(InbandError::Remote(
            "No space left on device".into()
        )))
    );
}

#[test]
fn a_damaged_download_fails_its_check_and_tells_tsz() {
    let entries = vec![entry(&["a"], false, content(5000, 5))];
    let (pane, result) = run(Pane::default(), false, move |remote| {
        tsz(
            remote,
            &entries,
            TszOptions {
                damage_md5: true,
                ..TszOptions::default()
            },
        )
    });
    assert_eq!(
        pane.outcome,
        Some(Outcome::Failed(InbandError::Checksum { index: 0 }))
    );
    assert!(result.unwrap_err().contains("damaged"));
}

#[test]
fn a_windows_remote_gets_its_line_endings() {
    let pane = Pane {
        uploads: upload_files(),
        ..Pane::default()
    };
    let (pane, saved) = run(pane, true, |remote| trz(remote, false));
    assert_eq!(saved.unwrap().len(), 3);
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 3 }));
}

#[test]
fn a_silent_tsz_times_out_after_the_save_location_is_chosen() {
    let scan = Detector::new().feed(b"::TRZSZ:TRANSFER:S:1.1.6:0013253960000\r\n");
    let (mut session, events) = InbandSession::start(scan.handshake.unwrap());
    assert_eq!(session.protocol(), Protocol::Trzsz);
    assert_eq!(session.direction(), Direction::Download);
    assert_eq!(events, [InbandEvent::ChooseSaveLocation]);
    let start = Instant::now();
    // Choosing takes as long as it takes.
    assert!(session.tick(start).is_empty());
    assert!(session.tick(start + Duration::from_secs(100)).is_empty());
    let action = session.confirm_save_location();
    assert!(matches!(&action[..], [InbandEvent::Write(line)] if line.starts_with(b"#ACT:")));
    // The clock runs from the last moment the session waited on the user.
    assert!(session.tick(start + Duration::from_secs(101)).is_empty());
    assert!(session.tick(start + Duration::from_secs(129)).is_empty());
    let ended = session.tick(start + Duration::from_secs(130));
    assert!(matches!(&ended[0], InbandEvent::Write(line) if line.starts_with(b"#fail:")));
    assert_eq!(
        ended[1],
        InbandEvent::Finished {
            outcome: Outcome::Failed(InbandError::Timeout),
            leftover: Vec::new()
        }
    );
}

/// One `tsz` protocol line as it reaches the pane.
fn tsz_line(kind: &str, value: &str) -> Vec<u8> {
    format!("#{kind}:{value}\r\n").into_bytes()
}

/// A session downloading one file of `size` bytes from `tsz`, waiting for its data.
fn downloading(size: usize) -> InbandSession {
    let scan = Detector::new().feed(b"::TRZSZ:TRANSFER:S:1.1.6:0013253960000\r\n");
    let (mut session, _) = InbandSession::start(scan.handshake.unwrap());
    assert!(matches!(
        &session.confirm_save_location()[..],
        [InbandEvent::Write(line)] if line.starts_with(b"#ACT:")
    ));
    let config = json!({"lang": "go", "binary": false, "directory": false, "protocol": 2});
    assert!(
        session
            .feed(&tsz_line("CFG", &encode(config.to_string().as_bytes())))
            .is_empty()
    );
    assert!(matches!(
        &session.feed(&tsz_line("NUM", "1"))[..],
        [InbandEvent::Write(_)]
    ));
    assert!(matches!(
        &session.feed(&tsz_line("NAME", &encode(b"big")))[..],
        [InbandEvent::IncomingFile(_)]
    ));
    assert!(matches!(
        &session.decide_incoming(IncomingDecision::ACCEPT)[..],
        [InbandEvent::Write(_)]
    ));
    assert!(matches!(
        &session.feed(&tsz_line("SIZE", &size.to_string()))[..],
        [InbandEvent::Write(_)]
    ));
    session
}

fn writes(events: &[InbandEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            InbandEvent::Write(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_stop_with_the_final_tsz_batch_queued_still_writes_succ_and_exit() {
    let mut session = downloading(3);
    let data = session.feed(&tsz_line("DATA", &encode(b"abc")));
    assert!(matches!(
        &data[..],
        [
            InbandEvent::FileData { .. },
            InbandEvent::Write(_),
            InbandEvent::Progress { .. }
        ]
    ));
    // The MD5 line ends the transfer on this side: its batch confirms the MD5, then
    // tells `tsz` to exit.
    let batch = session.feed(&tsz_line("MD5", &encode(&Md5::digest(b"abc"))));
    let completed = InbandEvent::Finished {
        outcome: Outcome::Completed { files: 1 },
        leftover: Vec::new(),
    };
    assert_eq!(batch.last(), Some(&completed));
    let lines = writes(&batch);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("#SUCC:") && lines[1].starts_with("#EXIT:"));
    assert!(session.is_finished());
    // The user presses Stop with that whole batch unhandled: no file content is lost,
    // so the completion stands and `tsz` still gets both lines.
    let kept = session.cancel_dropping(batch.clone());
    assert_eq!(writes(&kept), lines);
    assert_eq!(kept.last(), Some(&completed));
    assert_eq!(kept.len(), 3);
    // With only the #EXIT left unhandled, that is what goes out.
    let exit = batch
        .iter()
        .position(|event| matches!(event, InbandEvent::Write(line) if line.starts_with(b"#EXIT:")))
        .unwrap();
    assert_eq!(
        session.cancel_dropping(batch[exit..].to_vec()),
        batch[exit..]
    );
}

#[test]
fn a_stop_as_tsz_finishes_lets_the_remote_program_exit() {
    // The stand-in reports an error unless it receives #EXIT after the last #SUCC.
    let entries = vec![entry(&["a"], false, content(5000, 6))];
    let pane = Pane {
        stop_on_completed: true,
        ..Pane::default()
    };
    let sent = entries.clone();
    let (pane, names) = run(pane, false, move |remote| {
        tsz(remote, &sent, TszOptions::default())
    });
    assert_eq!(names, Ok(vec!["a".to_owned()]));
    assert_eq!(pane.outcome, Some(Outcome::Completed { files: 1 }));
    assert_eq!(pane.downloads[&0].1, entries[0].2);
    assert!(pane.terminal.ends_with(b"\r\nuser@host:~$ "));
}

#[test]
fn a_failed_write_in_the_final_tsz_batch_tells_tsz_instead_of_exiting() {
    let mut session = downloading(3);
    // One read holds the last data and the MD5, so the batch completes the transfer.
    let mut read = tsz_line("DATA", &encode(b"abc"));
    read.extend(tsz_line("MD5", &encode(&Md5::digest(b"abc"))));
    let batch = session.feed(&read);
    assert!(matches!(batch.first(), Some(InbandEvent::FileData { .. })));
    assert!(matches!(
        batch.last(),
        Some(InbandEvent::Finished {
            outcome: Outcome::Completed { .. },
            ..
        })
    ));
    // Saving that data fails: `tsz` is told so rather than told the file was saved.
    let kept = session.fail_locally_dropping("disk full", batch[1..].to_vec());
    let failed = Outcome::Failed(InbandError::Local("disk full".into()));
    let lines = writes(&kept);
    assert_eq!(lines.len(), 1);
    let value = lines[0]
        .strip_prefix("#fail:")
        .and_then(|line| line.strip_suffix('\n'))
        .expect("a #fail line");
    assert_eq!(decode_text(value), "disk full");
    assert_eq!(
        kept.last(),
        Some(&InbandEvent::Finished {
            outcome: failed,
            leftover: Vec::new()
        })
    );
    // A Stop that drops that data is reported, and told, as a cancel.
    let kept = session.cancel_dropping(batch);
    assert_eq!(writes(&kept).len(), 1);
    assert_eq!(
        decode_text(writes(&kept)[0].trim_start_matches("#fail:").trim_end()),
        "Stopped"
    );
    assert!(matches!(
        kept.last(),
        Some(InbandEvent::Finished {
            outcome: Outcome::Cancelled,
            ..
        })
    ));
}

#[test]
fn a_checksum_failure_queued_at_a_stop_still_tells_tsz() {
    let mut session = downloading(3);
    let mut read = tsz_line("DATA", &encode(b"abc"));
    read.extend(tsz_line("MD5", &encode(&Md5::digest(b"abd"))));
    let batch = session.feed(&read);
    let damaged = InbandEvent::Finished {
        outcome: Outcome::Failed(InbandError::Checksum { index: 0 }),
        leftover: Vec::new(),
    };
    assert_eq!(batch.last(), Some(&damaged));
    let kept = session.cancel_dropping(batch[1..].to_vec());
    assert_eq!(kept.last(), Some(&damaged));
    assert!(
        writes(&kept)
            .last()
            .is_some_and(|line| line.starts_with("#fail:"))
    );
}

#[test]
fn a_failed_write_after_tsz_aborted_in_the_same_batch_still_ends_the_session() {
    let mut session = downloading(6000);
    let line = tsz_line;
    // One read: a data chunk, then `tsz` (interrupted) reports a failure and exits.
    let prompt = b"user@host:~$ ";
    let mut read = line("DATA", &encode(&content(3000, 1)));
    read.extend(line("fail", &encode(b"Interrupted")));
    read.extend_from_slice(prompt);
    let events = session.feed(&read);
    assert!(matches!(
        events.first(),
        Some(InbandEvent::FileData { offset: 0, .. })
    ));
    assert!(matches!(events[1], InbandEvent::Write(ref line) if line.starts_with(b"#SUCC:")));
    let finished = InbandEvent::Finished {
        outcome: Outcome::Failed(InbandError::Remote("Interrupted".into())),
        leftover: prompt.to_vec(),
    };
    assert_eq!(events.last(), Some(&finished));
    // Saving that chunk fails: no new write, and only the Finished is handled.
    assert!(session.is_finished());
    assert!(session.fail_locally("disk full").is_empty());
    assert!(session.cancel().is_empty());
    assert_eq!(
        session.fail_locally_dropping("disk full", events[1..].to_vec()),
        [finished]
    );
}
