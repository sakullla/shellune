//! Bounded terminal output with lossless backpressure and bounded UI batches.
use std::sync::Arc;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};

const QUEUED_BYTES: usize = 1024 * 1024;
const CHUNK: usize = 16 * 1024;
const BATCH_BYTES: usize = 64 * 1024;
const BATCH_EVENTS: usize = 64;

/// A coalesced wakeup for the single consumer of an SSH terminal's event queue.
/// Data, exit and status still come from the same ordered queue.
#[derive(Clone, Default)]
pub struct OutputReady(Arc<Notify>);

impl OutputReady {
    /// Waits until the consumer should drain again. A send before the wait is remembered.
    pub async fn wait(&self) {
        self.0.notified().await;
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
    // Control events must remain ordered with output, without waiting for byte space.
    pub(crate) fn send(&self, event: T) -> Result<(), ()> {
        self.enqueue(Entry {
            event,
            bytes: 0,
            _permit: None,
        })
    }

    fn enqueue(&self, entry: Entry<T>) -> Result<(), ()> {
        self.tx.send(entry).map_err(|_| ())?;
        self.ready.0.notify_one();
        Ok(())
    }

    pub(crate) async fn data(&self, data: &[u8], wrap: impl Fn(Vec<u8>) -> T) -> Result<(), ()> {
        for chunk in data.chunks(CHUNK) {
            // Charge small chunks too, so per-message overhead is bounded.
            let permit = self
                .budget
                .clone()
                .acquire_many_owned(chunk.len().max(1024) as u32)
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

    pub(crate) fn try_recv(&mut self) -> Result<T, mpsc::error::TryRecvError> {
        self.rx.try_recv().map(|entry| entry.event)
    }

    pub(crate) fn drain(&mut self) -> Vec<T> {
        let mut events = Vec::new();
        let mut bytes = 0;
        while events.len() < BATCH_EVENTS && bytes < BATCH_BYTES {
            let Ok(entry) = self.rx.try_recv() else { break };
            bytes += entry.bytes;
            events.push(entry.event);
        }
        if !self.rx.is_empty() {
            self.ready.0.notify_one();
        }
        events
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        self.budget.close();
    }
}
