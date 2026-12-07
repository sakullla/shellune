//! The trzsz client (<https://trzsz.github.io>), direct terminal mode only (no tmux
//! mode).
//!
//! The remote `trz` (upload, `trz -d` for directories) or `tsz` (download) prints a
//! magic line and then exchanges text lines with this end, one per step:
//! `#TYPE:value` followed by a newline (`!` and a newline when the remote end runs
//! Windows). Numbers are decimal; strings and binary values are zlib-compressed and
//! base64-encoded. Each step is confirmed by the other side with `#SUCC:` and the same
//! value; `#fail:`/`#FAIL:` carry an error and end the transfer.
//!
//! ```text
//! client                         server
//!                                ::TRZSZ:TRANSFER:R:1.1.6:<id>
//! #ACT:{confirm,…}
//!                                #CFG:{directory,max_buf_size,…}
//! #NUM:n                         #SUCC:n                  (upload; download mirrors it)
//! #NAME:name | {path_id,…}       #SUCC:saved name
//! #SIZE:bytes                    #SUCC:bytes
//! #DATA:chunk …                  #SUCC:chunk length …
//! #MD5:digest                    #SUCC:digest
//! #EXIT:message
//! ```
//!
//! Only base64 frames are used (the client declines binary mode), and the client
//! offers protocol 2.

use std::io::{Read, Write};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use md5::{Digest, Md5};
use serde_json::{Value, json};

use crate::{
    Direction, Handshake, InbandError, InbandEvent, IncomingDecision, IncomingFile, Outcome,
    OutgoingFile, Owed, TrzszHandshake, Watchdog, clean_path,
};

/// The trzsz version this client reports.
pub const CLIENT_VERSION: &str = "1.1.6";
/// The protocol version this client speaks.
pub const PROTOCOL: i64 = 2;
/// The longest line accepted from the remote end.
const MAX_LINE: usize = 32 * 1024 * 1024;
/// Bytes per uploaded `#DATA` line, unless the remote end allows less.
const UPLOAD_CHUNK: usize = 64 * 1024;

/// Compresses and base64-encodes a value the way trzsz frames it.
pub fn encode(data: &[u8]) -> String {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    // Writing to a Vec cannot fail.
    let _ = encoder.write_all(data);
    STANDARD.encode(encoder.finish().unwrap_or_default())
}

/// Decodes a trzsz value, refusing one that inflates beyond `limit` bytes.
pub fn decode(text: &str, limit: usize) -> Result<Vec<u8>, String> {
    let compressed = STANDARD
        .decode(text.trim())
        .map_err(|error| format!("bad base64: {error}"))?;
    let mut out = Vec::new();
    ZlibDecoder::new(compressed.as_slice())
        .take(limit as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|error| format!("bad zlib data: {error}"))?;
    if out.len() > limit {
        return Err(format!("a value exceeds {limit} bytes"));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    ChooseFiles,
    ChooseLocation,
    /// `#ACT` sent; waiting for `#CFG`.
    Config,
    // Upload: waiting for the server to confirm a step.
    NumAck(u64),
    NameAck,
    SizeAck(u64),
    /// Waiting for the window to read the next chunk.
    Reading,
    DataAck(u64),
    Md5Ack(Vec<u8>),
    // Download: waiting for the server's next step.
    Num,
    Name,
    /// Waiting for the user to decide on the offered entry.
    Decide,
    Size,
    Data,
    Md5,
    Done,
}

#[derive(Debug)]
struct Incoming {
    index: usize,
    path: Vec<String>,
    is_dir: bool,
    size: u64,
    received: u64,
    skip: bool,
}

/// Why a step ended the transfer.
struct Failure {
    outcome: Outcome,
    /// Tell the remote end with a `#fail:` line.
    notify: bool,
}

impl Failure {
    fn protocol(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::Failed(InbandError::Protocol(message.into())),
            notify: true,
        }
    }
}

/// A trzsz transfer, this end being the client.
#[derive(Debug)]
pub struct TrzszSession {
    handshake: TrzszHandshake,
    buf: Vec<u8>,
    newline: String,
    stage: Stage,
    directory: bool,
    max_chunk: usize,
    // Upload.
    files: Vec<OutgoingFile>,
    /// Indices into `files` that are sent, in order.
    order: Vec<usize>,
    current: usize,
    offset: u64,
    // Download.
    entries: u64,
    entry: u64,
    incoming: Option<Incoming>,
    md5: Md5,
    saved: Vec<String>,
    completed: usize,
    watchdog: Watchdog,
    /// The session finished on its own side (completed, declined, or failed and told
    /// the remote end), so the remote end still waits for the writes of its last batch.
    ended_here: bool,
}

impl TrzszSession {
    /// Starts from a detected magic line (the handshake's bytes begin with it).
    pub fn start(handshake: Handshake) -> (Self, Vec<InbandEvent>) {
        let info = handshake.trzsz.unwrap_or(TrzszHandshake {
            mode: if handshake.direction == Direction::Download {
                'S'
            } else {
                'R'
            },
            version: String::new(),
            unique_id: None,
            remote_windows: false,
        });
        let mut buf = handshake.bytes;
        // The magic line itself has been read.
        let line_end = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |p| p + 1);
        buf.drain(..line_end);
        let newline = if info.remote_windows { "!\n" } else { "\n" }.to_owned();
        let (stage, event) = match info.mode {
            'S' => (Stage::ChooseLocation, InbandEvent::ChooseSaveLocation),
            mode => (
                Stage::ChooseFiles,
                InbandEvent::ChooseUpload {
                    directory: mode == 'D',
                },
            ),
        };
        let session = Self {
            directory: info.mode == 'D',
            handshake: info,
            buf,
            newline,
            stage,
            max_chunk: UPLOAD_CHUNK,
            files: Vec::new(),
            order: Vec::new(),
            current: 0,
            offset: 0,
            entries: 0,
            entry: 0,
            incoming: None,
            md5: Md5::new(),
            saved: Vec::new(),
            completed: 0,
            watchdog: Watchdog::default(),
            ended_here: false,
        };
        (session, vec![event])
    }

    pub fn direction(&self) -> Direction {
        if self.handshake.mode == 'S' {
            Direction::Download
        } else {
            Direction::Upload
        }
    }

    /// The handshake that started the transfer.
    pub fn handshake(&self) -> &TrzszHandshake {
        &self.handshake
    }

    pub fn is_finished(&self) -> bool {
        self.stage == Stage::Done
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() {
            return events;
        }
        self.buf.extend_from_slice(bytes);
        self.process(&mut events);
        events
    }

    pub fn choose_upload(&mut self, files: Vec<OutgoingFile>) -> Vec<InbandEvent> {
        if self.stage != Stage::ChooseFiles {
            return Vec::new();
        }
        let mut events = Vec::new();
        // Without `-d` the remote end takes files only.
        let order: Vec<usize> = (0..files.len())
            .filter(|&index| self.directory || !files[index].is_dir)
            .collect();
        for index in (0..files.len()).filter(|index| !order.contains(index)) {
            events.push(InbandEvent::FileSkipped { index });
        }
        if order.is_empty() {
            events.extend(self.decline(Outcome::Cancelled));
            return events;
        }
        self.files = files;
        self.order = order;
        events.push(self.action(true));
        self.stage = Stage::Config;
        self.process(&mut events);
        events
    }

    pub fn confirm_save_location(&mut self) -> Vec<InbandEvent> {
        if self.stage != Stage::ChooseLocation {
            return Vec::new();
        }
        let mut events = vec![self.action(true)];
        self.stage = Stage::Config;
        self.process(&mut events);
        events
    }

    pub fn decide_incoming(&mut self, decision: IncomingDecision) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.stage != Stage::Decide {
            return events;
        }
        let Some(incoming) = &mut self.incoming else {
            return events;
        };
        let reported = match decision {
            IncomingDecision::Accept { reported_name } => {
                reported_name.unwrap_or_else(|| incoming.path[0].clone())
            }
            IncomingDecision::Skip => {
                incoming.skip = true;
                incoming.path[0].clone()
            }
        };
        let line = self.line("SUCC", &encode(reported.as_bytes()));
        events.push(line);
        if !self.saved.contains(&reported) {
            self.saved.push(reported);
        }
        let (index, is_dir, skip) = match &self.incoming {
            Some(incoming) => (incoming.index, incoming.is_dir, incoming.skip),
            None => return events,
        };
        if is_dir {
            events.push(if skip {
                InbandEvent::FileSkipped { index }
            } else {
                self.completed += 1;
                InbandEvent::FileCompleted { index }
            });
            self.next_download(&mut events);
        } else {
            self.stage = Stage::Size;
        }
        self.process(&mut events);
        events
    }

    pub fn supply(&mut self, index: usize, offset: u64, data: &[u8]) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.stage != Stage::Reading
            || self.order.get(self.current) != Some(&index)
            || offset != self.offset
        {
            return events;
        }
        let size = self.files[index].size;
        let remaining = usize::try_from(size - self.offset).unwrap_or(usize::MAX);
        let data = &data[..data.len().min(remaining)];
        if data.is_empty() {
            let failure = Failure {
                outcome: Outcome::Failed(InbandError::Local(format!(
                    "{} ended before its {size} bytes",
                    self.files[index].name()
                ))),
                notify: true,
            };
            self.fail(failure, &mut events);
            return events;
        }
        self.md5.update(data);
        self.offset += data.len() as u64;
        events.push(self.line("DATA", &encode(data)));
        self.stage = Stage::DataAck(data.len() as u64);
        self.process(&mut events);
        events
    }

    pub fn cancel(&mut self) -> Vec<InbandEvent> {
        self.decline(Outcome::Cancelled)
    }

    pub fn fail_locally(&mut self, reason: String) -> Vec<InbandEvent> {
        self.decline(Outcome::Failed(InbandError::Local(reason)))
    }

    /// The queued writes still owed to the remote end once a cancel with `outcome`
    /// found the session finished (see the crate docs): all of them when the session
    /// ended on its own side, as the remote end waits for each reply; none when the
    /// remote end ended it with `#fail:`.
    pub(crate) fn owed(&self, outcome: &Outcome) -> Owed {
        if self.is_finished() && self.ended_here {
            Owed::Every {
                refusal: self.fail_line(outcome),
            }
        } else {
            Owed::Nothing
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        if self.is_finished() {
            return events;
        }
        let waiting_locally = matches!(
            self.stage,
            Stage::ChooseFiles | Stage::ChooseLocation | Stage::Reading | Stage::Decide
        );
        if self.watchdog.expired(now, waiting_locally) {
            self.fail(
                Failure {
                    outcome: Outcome::Failed(InbandError::Timeout),
                    notify: true,
                },
                &mut events,
            );
        }
        events
    }

    /// Ends the transfer from this side: declines before `#ACT`, stops after it.
    fn decline(&mut self, outcome: Outcome) -> Vec<InbandEvent> {
        let mut events = Vec::new();
        match self.stage {
            Stage::Done => {}
            Stage::ChooseFiles | Stage::ChooseLocation => {
                events.push(self.action(false));
                self.finish(outcome, true, &mut events);
            }
            _ => self.fail(
                Failure {
                    outcome,
                    notify: true,
                },
                &mut events,
            ),
        }
        events
    }

    fn line(&self, kind: &str, value: &str) -> InbandEvent {
        InbandEvent::Write(format!("#{kind}:{value}{}", self.newline).into_bytes())
    }

    fn action(&self, confirm: bool) -> InbandEvent {
        // The framing follows trzsz-go, so the client reports itself as one.
        let action = json!({
            "lang": "go",
            "confirm": confirm,
            "version": CLIENT_VERSION,
            "newline": self.newline,
            "protocol": PROTOCOL,
            "binary": false,
            "support_dir": true,
        });
        self.line("ACT", &encode(action.to_string().as_bytes()))
    }

    /// Ends the session; `here` when it ended on this side and the remote end still
    /// waits for the writes of this batch.
    fn finish(&mut self, outcome: Outcome, here: bool, events: &mut Vec<InbandEvent>) {
        self.stage = Stage::Done;
        self.ended_here = here;
        events.push(InbandEvent::Finished {
            outcome,
            leftover: std::mem::take(&mut self.buf),
        });
    }

    /// The `#fail:` line that tells the remote end the transfer ended with `outcome`.
    fn fail_line(&self, outcome: &Outcome) -> Vec<u8> {
        let message = match outcome {
            Outcome::Cancelled => "Stopped".to_owned(),
            Outcome::Failed(error) => error.to_string(),
            Outcome::Completed { .. } => String::new(),
        };
        format!("#fail:{}{}", encode(message.as_bytes()), self.newline).into_bytes()
    }

    fn fail(&mut self, failure: Failure, events: &mut Vec<InbandEvent>) {
        if failure.notify {
            events.push(InbandEvent::Write(self.fail_line(&failure.outcome)));
        }
        self.finish(failure.outcome, failure.notify, events);
    }

    fn complete(&mut self, events: &mut Vec<InbandEvent>) {
        let count = self.saved.len();
        let mut message = format!(
            "Saved {count} {}",
            if count == 1 {
                "file/directory"
            } else {
                "files/directories"
            }
        );
        for name in &self.saved {
            message.push_str("\r\n- ");
            message.push_str(name);
        }
        events.push(self.line("EXIT", &encode(message.as_bytes())));
        self.finish(
            Outcome::Completed {
                files: self.completed,
            },
            true,
            events,
        );
    }

    fn waiting_locally(&self) -> bool {
        matches!(
            self.stage,
            Stage::ChooseFiles | Stage::ChooseLocation | Stage::Reading | Stage::Decide
        )
    }

    fn process(&mut self, events: &mut Vec<InbandEvent>) {
        while !self.is_finished() && !self.waiting_locally() {
            let Some(end) = self.buf.iter().position(|&b| b == b'\n') else {
                if self.buf.len() > MAX_LINE {
                    self.fail(Failure::protocol("a line exceeds 32 MiB"), events);
                }
                return;
            };
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            let Some((kind, value)) = parse_line(&line) else {
                continue;
            };
            self.watchdog.progress();
            if let Err(failure) = self.on_line(&kind, &value, events) {
                self.fail(failure, events);
            }
        }
    }

    fn on_line(
        &mut self,
        kind: &str,
        value: &str,
        events: &mut Vec<InbandEvent>,
    ) -> Result<(), Failure> {
        if kind.eq_ignore_ascii_case("fail") {
            let message = decode(value, 64 * 1024)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_else(|_| value.to_owned());
            return Err(Failure {
                outcome: Outcome::Failed(InbandError::Remote(message)),
                notify: false,
            });
        }
        let expected = match &self.stage {
            Stage::Config => "CFG",
            Stage::NumAck(_)
            | Stage::NameAck
            | Stage::SizeAck(_)
            | Stage::DataAck(_)
            | Stage::Md5Ack(_) => "SUCC",
            Stage::Num => "NUM",
            Stage::Name => "NAME",
            Stage::Size => "SIZE",
            Stage::Data => "DATA",
            Stage::Md5 => "MD5",
            _ => return Ok(()),
        };
        if kind != expected {
            return Err(Failure::protocol(format!(
                "expected #{expected} but received #{kind}"
            )));
        }
        match self.stage.clone() {
            Stage::Config => self.on_config(value, events),
            Stage::NumAck(count) => {
                expect_number(value, count)?;
                self.send_name(events);
                Ok(())
            }
            Stage::NameAck => {
                let name = decode_string(value)?;
                let index = self.order[self.current];
                self.saved.push(name);
                if self.files[index].is_dir {
                    self.completed += 1;
                    events.push(InbandEvent::FileCompleted { index });
                    self.current += 1;
                    self.next_upload(events);
                } else {
                    let size = self.files[index].size;
                    events.push(self.line("SIZE", &size.to_string()));
                    self.stage = Stage::SizeAck(size);
                }
                Ok(())
            }
            Stage::SizeAck(size) => {
                expect_number(value, size)?;
                self.offset = 0;
                self.md5 = Md5::new();
                self.after_chunk(events);
                Ok(())
            }
            Stage::DataAck(len) => {
                expect_number(value, len)?;
                let index = self.order[self.current];
                events.push(InbandEvent::Progress {
                    index,
                    transferred: self.offset,
                    total: Some(self.files[index].size),
                });
                self.after_chunk(events);
                Ok(())
            }
            Stage::Md5Ack(digest) => {
                if decode(value, 64).map_err(Failure::protocol)? != digest {
                    return Err(Failure::protocol("the remote end confirmed another MD5"));
                }
                self.completed += 1;
                events.push(InbandEvent::FileCompleted {
                    index: self.order[self.current],
                });
                self.current += 1;
                self.next_upload(events);
                Ok(())
            }
            Stage::Num => {
                let count = parse_number(value)?;
                events.push(self.line("SUCC", &count.to_string()));
                self.entries = count;
                self.entry = 0;
                if count == 0 {
                    self.complete(events);
                } else {
                    self.stage = Stage::Name;
                }
                Ok(())
            }
            Stage::Name => self.on_name(value, events),
            Stage::Size => {
                let size = parse_number(value)?;
                events.push(self.line("SUCC", &size.to_string()));
                let Some(incoming) = &mut self.incoming else {
                    return Err(Failure::protocol("#SIZE without #NAME"));
                };
                incoming.size = size;
                self.md5 = Md5::new();
                self.stage = if size == 0 { Stage::Md5 } else { Stage::Data };
                Ok(())
            }
            Stage::Data => {
                let Some(incoming) = &mut self.incoming else {
                    return Err(Failure::protocol("#DATA without #NAME"));
                };
                let remaining =
                    usize::try_from(incoming.size - incoming.received).unwrap_or(usize::MAX);
                let data = decode(value, remaining).map_err(Failure::protocol)?;
                if data.is_empty() {
                    return Err(Failure::protocol("an empty #DATA chunk"));
                }
                self.md5.update(&data);
                let offset = incoming.received;
                incoming.received += data.len() as u64;
                let (index, received, size) = (incoming.index, incoming.received, incoming.size);
                let len = data.len();
                if !incoming.skip {
                    events.push(InbandEvent::FileData {
                        index,
                        offset,
                        data,
                    });
                }
                events.push(self.line("SUCC", &len.to_string()));
                events.push(InbandEvent::Progress {
                    index,
                    transferred: received,
                    total: Some(size),
                });
                if received >= size {
                    self.stage = Stage::Md5;
                }
                Ok(())
            }
            Stage::Md5 => {
                let digest = decode(value, 64).map_err(Failure::protocol)?;
                let ours = self.md5.finalize_reset().to_vec();
                let Some(incoming) = self.incoming.take() else {
                    return Err(Failure::protocol("#MD5 without #NAME"));
                };
                if digest != ours {
                    return Err(Failure {
                        outcome: Outcome::Failed(InbandError::Checksum {
                            index: incoming.index,
                        }),
                        notify: true,
                    });
                }
                events.push(self.line("SUCC", &encode(&ours)));
                events.push(if incoming.skip {
                    InbandEvent::FileSkipped {
                        index: incoming.index,
                    }
                } else {
                    self.completed += 1;
                    InbandEvent::FileCompleted {
                        index: incoming.index,
                    }
                });
                self.next_download(events);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn on_config(&mut self, value: &str, events: &mut Vec<InbandEvent>) -> Result<(), Failure> {
        let config: Value =
            serde_json::from_slice(&decode(value, 1024 * 1024).map_err(Failure::protocol)?)
                .map_err(|error| Failure::protocol(format!("bad #CFG: {error}")))?;
        if config.get("binary").and_then(Value::as_bool) == Some(true) {
            return Err(Failure::protocol("the remote end asked for binary mode"));
        }
        if let Some(directory) = config.get("directory").and_then(Value::as_bool) {
            self.directory = directory;
        }
        if let Some(newline) = config.get("newline").and_then(Value::as_str)
            && !newline.is_empty()
            && newline.ends_with('\n')
            && newline.len() <= 4
        {
            self.newline = newline.to_owned();
        }
        if let Some(max) = config.get("max_buf_size").and_then(Value::as_u64)
            && max > 0
        {
            self.max_chunk = UPLOAD_CHUNK.min(usize::try_from(max).unwrap_or(usize::MAX));
        }
        match self.direction() {
            Direction::Upload => {
                let count = self.order.len() as u64;
                events.push(self.line("NUM", &count.to_string()));
                self.stage = Stage::NumAck(count);
            }
            Direction::Download => self.stage = Stage::Num,
        }
        Ok(())
    }

    fn on_name(&mut self, value: &str, events: &mut Vec<InbandEvent>) -> Result<(), Failure> {
        let name = decode_string(value)?;
        let (path, is_dir) = if self.directory {
            let entry: Value = serde_json::from_str(&name)
                .map_err(|error| Failure::protocol(format!("bad #NAME: {error}")))?;
            let parts: Vec<&str> = entry
                .get("path_name")
                .and_then(Value::as_array)
                .map(|parts| parts.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let is_dir = entry
                .get("is_dir")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (clean_path(parts), is_dir)
        } else {
            // Without `-d` an entry is a single file named by its last component.
            let path: Vec<String> = clean_path([name.as_str()]).pop().into_iter().collect();
            (path, false)
        };
        if path.is_empty() {
            return Err(Failure::protocol(format!("unusable file name {name:?}")));
        }
        let index = self.entry as usize;
        events.push(InbandEvent::IncomingFile(IncomingFile {
            index,
            path: path.clone(),
            is_dir,
            size: None,
            modified: None,
        }));
        self.incoming = Some(Incoming {
            index,
            path,
            is_dir,
            size: 0,
            received: 0,
            skip: false,
        });
        self.stage = Stage::Decide;
        Ok(())
    }

    fn next_download(&mut self, events: &mut Vec<InbandEvent>) {
        self.incoming = None;
        self.entry += 1;
        if self.entry >= self.entries {
            self.complete(events);
        } else {
            self.stage = Stage::Name;
        }
    }

    fn send_name(&mut self, events: &mut Vec<InbandEvent>) {
        let file = &self.files[self.order[self.current]];
        let name = if self.directory {
            json!({
                "path_id": file.path_id,
                "path_name": file.path,
                "is_dir": file.is_dir,
            })
            .to_string()
        } else {
            file.name().to_owned()
        };
        events.push(self.line("NAME", &encode(name.as_bytes())));
        self.stage = Stage::NameAck;
    }

    fn next_upload(&mut self, events: &mut Vec<InbandEvent>) {
        if self.current < self.order.len() {
            self.send_name(events);
        } else {
            self.complete(events);
        }
    }

    /// After a confirmed chunk (or size): asks for the next chunk or sends the MD5.
    fn after_chunk(&mut self, events: &mut Vec<InbandEvent>) {
        let index = self.order[self.current];
        let size = self.files[index].size;
        if self.offset >= size {
            let digest = self.md5.finalize_reset().to_vec();
            events.push(self.line("MD5", &encode(&digest)));
            self.stage = Stage::Md5Ack(digest);
        } else {
            let len = usize::try_from(size - self.offset)
                .unwrap_or(usize::MAX)
                .min(self.max_chunk);
            events.push(InbandEvent::ReadFile {
                index,
                offset: self.offset,
                len,
            });
            self.stage = Stage::Reading;
        }
    }
}

/// Splits `#TYPE:value` out of a line, ignoring anything before the last `#` (noise a
/// terminal may add) and the line ending. Lines without one are noise.
fn parse_line(line: &[u8]) -> Option<(String, String)> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches(['\n', '\r', '!']);
    let start = text.rfind('#')?;
    let (kind, value) = text[start + 1..].split_once(':')?;
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some((kind.to_owned(), value.trim().to_owned()))
}

fn parse_number(value: &str) -> Result<u64, Failure> {
    value
        .trim()
        .parse()
        .map_err(|_| Failure::protocol(format!("expected a number, received {value:?}")))
}

fn expect_number(value: &str, expected: u64) -> Result<(), Failure> {
    let found = parse_number(value)?;
    if found != expected {
        return Err(Failure::protocol(format!(
            "the remote end confirmed {found} instead of {expected}"
        )));
    }
    Ok(())
}

fn decode_string(value: &str) -> Result<String, Failure> {
    decode(value, 1024 * 1024)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(Failure::protocol)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_through_the_trzsz_encoding() {
        let value = b"hello trzsz \x00\xff".repeat(100);
        let encoded = encode(&value);
        assert!(
            encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        );
        assert_eq!(decode(&encoded, value.len()).unwrap(), value);
        assert!(decode(&encoded, value.len() - 1).is_err());
        assert!(decode("not base64!", 10).is_err());
    }

    #[test]
    fn lines_are_split_from_noise_and_line_endings() {
        assert_eq!(
            parse_line(b"#SUCC:12\r\n"),
            Some(("SUCC".into(), "12".into()))
        );
        assert_eq!(
            parse_line(b"\x1b[0mjunk#NUM:3!\n"),
            Some(("NUM".into(), "3".into()))
        );
        assert_eq!(parse_line(b"plain output\n"), None);
    }
}
