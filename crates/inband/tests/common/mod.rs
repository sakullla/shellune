//! A pane stand-in shared by the protocol tests: it detects handshakes in what it
//! receives, runs the session and answers its requests from memory.
#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use shellune_inband::{
    Detector, InbandEvent, InbandSession, IncomingDecision, Outcome, OutgoingFile,
};

#[derive(Default)]
pub struct Pane {
    pub detector: Detector,
    pub session: Option<InbandSession>,
    pub terminal: Vec<u8>,
    pub outcome: Option<Outcome>,
    pub uploads: Vec<(OutgoingFile, Vec<u8>)>,
    pub downloads: BTreeMap<usize, (Vec<String>, Vec<u8>)>,
    pub decisions: VecDeque<IncomingDecision>,
    pub decline_location: bool,
    /// Leaves [`InbandEvent::ChooseSaveLocation`] unanswered (the user still chooses)
    /// until [`Self::confirm_location`].
    pub hold_location: bool,
    pub location_pending: bool,
    /// Leaves [`InbandEvent::IncomingFile`] unanswered (the user still decides) until
    /// [`Self::decide`].
    pub hold_decision: bool,
    pub decision_pending: bool,
    /// Cancels once this many bytes were received (downloads) or are to be read
    /// (uploads).
    pub cancel_after: Option<u64>,
    /// Writing incoming data fails (`fail_locally`) once this many bytes were received.
    pub fail_after: Option<u64>,
    /// The user presses Stop as the first file completes, with the rest of that batch
    /// still unhandled.
    pub stop_on_completed: bool,
    pub events: Vec<InbandEvent>,
    pub written: Vec<Vec<u8>>,
}

impl Pane {
    pub fn sending(files: &[(&str, Vec<u8>)]) -> Self {
        Self {
            uploads: files
                .iter()
                .map(|(name, content)| {
                    (
                        OutgoingFile::file(*name, content.len() as u64),
                        content.clone(),
                    )
                })
                .collect(),
            ..Self::default()
        }
    }

    /// Bytes from the other end; returns what this end writes back.
    pub fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        let events = match &mut self.session {
            Some(session) => session.feed(bytes),
            None => {
                let scan = self.detector.feed(bytes);
                self.terminal.extend(scan.output);
                let Some(handshake) = scan.handshake else {
                    return Vec::new();
                };
                let (session, events) = InbandSession::start(handshake);
                self.session = Some(session);
                events
            }
        };
        let mut out = Vec::new();
        self.handle(events, &mut out);
        out
    }

    /// The user picks the save location asked for earlier; returns what this end
    /// writes back.
    pub fn confirm_location(&mut self) -> Vec<u8> {
        assert!(self.location_pending, "a save location was asked for");
        self.location_pending = false;
        self.hold_location = false;
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        let events = session.confirm_save_location();
        let mut out = Vec::new();
        self.handle(events, &mut out);
        out
    }

    /// The user answers the offer shown earlier; returns what this end writes back.
    pub fn decide(&mut self, decision: IncomingDecision) -> Vec<u8> {
        assert!(self.decision_pending, "an offer was shown");
        self.decision_pending = false;
        self.hold_decision = false;
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        let events = session.decide_incoming(decision);
        let mut out = Vec::new();
        self.handle(events, &mut out);
        out
    }

    /// The session's clock; returns what this end writes back.
    pub fn tick(&mut self, now: Instant) -> Vec<u8> {
        let Some(session) = self.session.as_mut() else {
            return Vec::new();
        };
        let events = session.tick(now);
        let mut out = Vec::new();
        self.handle(events, &mut out);
        out
    }

    fn handle(&mut self, events: Vec<InbandEvent>, out: &mut Vec<u8>) {
        let mut queue: VecDeque<InbandEvent> = events.into();
        while let Some(event) = queue.pop_front() {
            self.events.push(event.clone());
            if let InbandEvent::Finished { outcome, leftover } = event {
                self.outcome = Some(outcome);
                self.session = None;
                let scan = self.detector.feed(&leftover);
                self.terminal.extend(scan.output);
                continue;
            }
            // After a cancel, requests the session made before it are moot; bytes it
            // wrote before it still go out.
            let Some(session) = self.session.as_mut() else {
                if let InbandEvent::Write(bytes) = event {
                    self.written.push(bytes.clone());
                    out.extend(bytes);
                }
                continue;
            };
            let more = match event {
                InbandEvent::Write(bytes) => {
                    self.written.push(bytes.clone());
                    out.extend(bytes);
                    Vec::new()
                }
                InbandEvent::ChooseUpload { .. } => session
                    .choose_upload(self.uploads.iter().map(|(file, _)| file.clone()).collect()),
                InbandEvent::ChooseSaveLocation if self.decline_location => session.cancel(),
                InbandEvent::ChooseSaveLocation if self.hold_location => {
                    self.location_pending = true;
                    Vec::new()
                }
                InbandEvent::ChooseSaveLocation => session.confirm_save_location(),
                InbandEvent::IncomingFile(file) if self.hold_decision => {
                    self.downloads
                        .insert(file.index, (file.path.clone(), Vec::new()));
                    self.decision_pending = true;
                    Vec::new()
                }
                InbandEvent::IncomingFile(file) => {
                    self.downloads
                        .insert(file.index, (file.path.clone(), Vec::new()));
                    session.decide_incoming(
                        self.decisions
                            .pop_front()
                            .unwrap_or(IncomingDecision::ACCEPT),
                    )
                }
                InbandEvent::FileData {
                    index,
                    offset,
                    data,
                } => {
                    let content = &mut self.downloads.get_mut(&index).expect("offered first").1;
                    assert_eq!(content.len() as u64, offset, "data arrives in order");
                    content.extend(data);
                    let total: u64 = self.downloads.values().map(|(_, c)| c.len() as u64).sum();
                    match (self.cancel_after, self.fail_after) {
                        (Some(limit), _) if total >= limit => {
                            self.cancel_after = None;
                            // What the session asked or wrote before is moot; a
                            // Finished already queued is still handled.
                            session.cancel_dropping(std::mem::take(&mut queue))
                        }
                        (_, Some(limit)) if total >= limit => {
                            self.fail_after = None;
                            session.fail_locally_dropping("disk full", std::mem::take(&mut queue))
                        }
                        _ => Vec::new(),
                    }
                }
                InbandEvent::FileCompleted { .. } if self.stop_on_completed => {
                    self.stop_on_completed = false;
                    session.cancel_dropping(std::mem::take(&mut queue))
                }
                InbandEvent::ReadFile { index, offset, len } => match self.cancel_after {
                    Some(limit) if offset >= limit => {
                        self.cancel_after = None;
                        session.cancel_dropping(std::mem::take(&mut queue))
                    }
                    _ => {
                        let content = &self.uploads[index].1;
                        let start = (offset as usize).min(content.len());
                        let end = (start + len).min(content.len());
                        session.supply(index, offset, &content[start..end])
                    }
                },
                _ => Vec::new(),
            };
            queue.extend(more);
        }
    }
}
