//! The session's event queue: bounded output with lossless backpressure.
//!
//! The same shape as the SSH crate's queue, so a pane drains a Telnet session the
//! way it drains an SSH one: data waits for space instead of being dropped, control
//! events stay in order with it, and a drain returns a bounded batch.

use std::sync::Arc;

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};

/// Output bytes held for the pane before the socket stops being read.
const QUEUED_BYTES: usize = 1024 * 1024;
/// The largest data event.
const CHUNK: usize = 16 * 1024;
/// The bytes one drain hands out at most.
const BATCH_BYTES: usize = 64 * 1024;
/// The events one drain hands out at most.
const BATCH_EVENTS: usize = 64;

/// A coalesced wakeup for the single consumer of a session's events.
///
/// An event queued before the wait started is remembered, so a consumer that drains
/// and then waits never misses one.
#[derive(Clone, Debug, Default)]
pub struct OutputReady(Arc<Notify>);

impl OutputReady {
    /// Waits until the consumer should drain again.
    pub async fn wait(&self) {
        self.0.notified().await;
    }

    fn notify(&self) {
        self.0.notify_one();
    }
}

struct Entry<T> {
    event: T,
    bytes: usize,
    _permit: Option<OwnedSemaphorePermit>,
}

pub(crate) struct Sender<T> {
    tx: mpsc::UnboundedSender<Entry<T>>,
    budget: Arc<Semaphore>,
    ready: OutputReady,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            budget: self.budget.clone(),
            ready: self.ready.clone(),
        }
    }
}

pub(crate) struct Receiver<T> {
    rx: mpsc::UnboundedReceiver<Entry<T>>,
    budget: Arc<Semaphore>,
    ready: OutputReady,
}

pub(crate) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let budget = Arc::new(Semaphore::new(QUEUED_BYTES));
    let ready = OutputReady::default();
    (
        Sender {
            tx,
            budget: budget.clone(),
            ready: ready.clone(),
        },
        Receiver { rx, budget, ready },
    )
}

impl<T> Sender<T> {
    /// Queues a control event at once; it is ordered with the data before it.
    pub(crate) fn send(&self, event: T) -> Result<(), ()> {
        self.enqueue(Entry {
            event,
            bytes: 0,
            _permit: None,
        })
    }

    fn enqueue(&self, entry: Entry<T>) -> Result<(), ()> {
        self.tx.send(entry).map_err(|_| ())?;
        self.ready.notify();
        Ok(())
    }

    /// Queues output, waiting while the consumer is a full budget behind.
    ///
    /// Fails once the consumer is gone.
    pub(crate) async fn data(&self, data: &[u8], wrap: impl Fn(Vec<u8>) -> T) -> Result<(), ()> {
        for chunk in data.chunks(CHUNK) {
            // Small chunks are charged too, so the per-event overhead is bounded.
            let charge = u32::try_from(chunk.len().max(1024)).unwrap_or(u32::MAX);
            let permit = self
                .budget
                .clone()
                .acquire_many_owned(charge)
                .await
                .map_err(|_| ())?;
            self.enqueue(Entry {
                event: wrap(chunk.to_vec()),
                bytes: chunk.len(),
                _permit: Some(permit),
            })?;
        }
        Ok(())
    }
}

impl<T> Receiver<T> {
    pub(crate) fn output_ready(&self) -> OutputReady {
        self.ready.clone()
    }

    /// A bounded batch of queued events. When more remain the consumer is woken again.
    pub(crate) fn drain(&mut self) -> Vec<T> {
        let mut events = Vec::new();
        let mut bytes = 0;
        while events.len() < BATCH_EVENTS && bytes < BATCH_BYTES {
            let Ok(entry) = self.rx.try_recv() else { break };
            bytes += entry.bytes;
            events.push(entry.event);
        }
        if !self.rx.is_empty() {
            self.ready.notify();
        }
        events
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        // A sender waiting for space learns the consumer is gone.
        self.budget.close();
    }
}
