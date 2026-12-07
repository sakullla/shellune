//! ZMODEM (Chuck Forsberg's 1988 specification, as `lrzsz` speaks it): hex, 16-bit and
//! 32-bit binary headers, ZDLE escaping, CRC-16/CRC-32 data subpackets and batches of
//! files. Crash recovery and remote commands are not offered.
//!
//! The remote end's first header decides the role: `ZRQINIT` (the remote end runs
//! `sz`) makes this end the receiver, `ZRINIT` (the remote end runs `rz`) the sender.

mod drain;
pub mod frame;
mod receive;
mod send;

use std::time::Instant;

use crate::{
    Direction, Handshake, InbandError, InbandEvent, IncomingDecision, Outcome, OutgoingFile, Owed,
};

/// A ZMODEM transfer in either direction.
#[derive(Debug)]
pub struct ZmodemSession {
    role: Role,
}

#[derive(Debug)]
enum Role {
    Send(send::Sender),
    Receive(receive::Receiver),
}

impl ZmodemSession {
    /// Starts from a detected handshake (its bytes begin with the remote end's
    /// `ZRQINIT` or `ZRINIT`).
    pub fn start(handshake: Handshake) -> (Self, Vec<InbandEvent>) {
        match handshake.direction {
            Direction::Upload => {
                let (sender, events) = send::Sender::start(&handshake.bytes);
                (
                    Self {
                        role: Role::Send(sender),
                    },
                    events,
                )
            }
            Direction::Download => {
                let (receiver, events) = receive::Receiver::start(&handshake.bytes);
                (
                    Self {
                        role: Role::Receive(receiver),
                    },
                    events,
                )
            }
        }
    }

    pub fn direction(&self) -> Direction {
        match self.role {
            Role::Send(_) => Direction::Upload,
            Role::Receive(_) => Direction::Download,
        }
    }

    pub fn is_finished(&self) -> bool {
        match &self.role {
            Role::Send(sender) => sender.is_finished(),
            Role::Receive(receiver) => receiver.is_finished(),
        }
    }

    /// Stopped early (cancelled, failed, or aborted by the remote end) and swallowing
    /// the frames the remote end still sends; [`InbandEvent::Finished`] follows.
    pub fn is_stopping(&self) -> bool {
        match &self.role {
            Role::Send(sender) => sender.is_stopping(),
            Role::Receive(receiver) => receiver.is_stopping(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Send(sender) => sender.feed(bytes),
            Role::Receive(receiver) => receiver.feed(bytes),
        }
    }

    pub fn choose_upload(&mut self, files: Vec<OutgoingFile>) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Send(sender) if files.is_empty() => sender.cancel(),
            Role::Send(sender) => sender.choose_upload(files),
            Role::Receive(_) => Vec::new(),
        }
    }

    pub fn confirm_save_location(&mut self) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Receive(receiver) => receiver.confirm_save_location(),
            Role::Send(_) => Vec::new(),
        }
    }

    pub fn decide_incoming(&mut self, decision: IncomingDecision) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Receive(receiver) => receiver.decide_incoming(decision),
            Role::Send(_) => Vec::new(),
        }
    }

    pub fn supply(&mut self, index: usize, offset: u64, data: &[u8]) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Send(sender) => sender.supply(index, offset, data),
            Role::Receive(_) => Vec::new(),
        }
    }

    pub fn cancel(&mut self) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Send(sender) => sender.cancel(),
            Role::Receive(receiver) => receiver.cancel(),
        }
    }

    pub fn fail_locally(&mut self, reason: String) -> Vec<InbandEvent> {
        let outcome = Outcome::Failed(InbandError::Local(reason));
        match &mut self.role {
            Role::Send(sender) => sender.end_with_cancel(outcome),
            Role::Receive(receiver) => receiver.end_with_cancel(outcome),
        }
    }

    /// The queued write still owed to the remote end once a cancel found the session
    /// finished or stopping: the one that ended it from this side (see the crate docs).
    pub(crate) fn owed(&self) -> Owed {
        match &self.role {
            Role::Send(sender) => sender.owed(),
            Role::Receive(receiver) => receiver.owed(),
        }
    }

    pub fn tick(&mut self, now: Instant) -> Vec<InbandEvent> {
        match &mut self.role {
            Role::Send(sender) => sender.tick(now),
            Role::Receive(receiver) => receiver.tick(now),
        }
    }
}
