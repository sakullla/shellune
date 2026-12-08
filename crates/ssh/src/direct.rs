//! A `direct-tcpip` channel of an authenticated connection, as a byte stream (R6).
//!
//! A protocol that rides on an SSH connection - a Telnet session behind a jump host -
//! needs the bytes of one channel to `host:port`, not a port on this computer. A
//! local forward would give it those bytes too, but through a listener every program
//! on this computer could connect to while it is open, borrowing the user's
//! authenticated connection. This module opens the channel itself and hands its two
//! directions back as an [`IoStream`]: nothing listens anywhere.
//!
//! * the channel is opened by the loop that owns the connection, so it uses exactly
//!   the trust and authentication the connection already decided;
//! * the bytes are pumped on that connection's runtime into an in-memory pipe, and the
//!   stream is the other end of the pipe, so it can be read and written from any
//!   runtime;
//! * the stream ends - its reads reach end-of-file - when the far end closes the
//!   channel or the connection ends, however it ends; dropping the stream closes the
//!   channel. A stream does not keep the connection open: closing the session that
//!   owns the connection ends the stream with it.

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::forwarding::ForwardFailure;
use crate::session::Command;
use crate::transport::IoStream;

/// A `direct-tcpip` channel the server has been asked to open (R6).
///
/// The answer arrives once: [`Self::try_take`] polls for it without blocking, which is
/// what a window that polls its attempts uses, and [`Self::wait`] awaits it.
#[derive(Debug)]
pub struct DirectTcpOpening {
    target: String,
    answer: Option<oneshot::Receiver<Result<IoStream, ForwardFailure>>>,
}

impl DirectTcpOpening {
    /// Sends the request to the loop that owns the connection.
    pub(crate) fn request(
        commands: &UnboundedSender<Command>,
        host: impl Into<String>,
        port: u16,
    ) -> Result<Self, ForwardFailure> {
        let host = host.into();
        let target = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let (reply, answer) = oneshot::channel();
        commands
            .send(Command::OpenStream { host, port, reply })
            .map_err(|_| ForwardFailure::CarrierLost)?;
        Ok(Self {
            target,
            answer: Some(answer),
        })
    }

    /// `host:port` the channel was asked to reach, for messages.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The answer, when it has arrived: `None` while the server has not answered.
    ///
    /// The answer is handed out once. A connection that ended before it answered is
    /// [`ForwardFailure::CarrierLost`], and so is every look after the answer was
    /// taken.
    pub fn try_take(&mut self) -> Option<Result<IoStream, ForwardFailure>> {
        let Some(answer) = self.answer.as_mut() else {
            return Some(Err(ForwardFailure::CarrierLost));
        };
        let outcome = match answer.try_recv() {
            Ok(outcome) => outcome,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => Err(ForwardFailure::CarrierLost),
        };
        self.answer = None;
        Some(outcome)
    }

    /// Waits for the answer.
    ///
    /// # Errors
    ///
    /// Returns why the channel was not opened: the server refused it, the target did
    /// not accept the connection, or the connection ended first.
    pub async fn wait(mut self) -> Result<IoStream, ForwardFailure> {
        match self.answer.take() {
            Some(answer) => answer.await.unwrap_or(Err(ForwardFailure::CarrierLost)),
            None => Err(ForwardFailure::CarrierLost),
        }
    }
}
