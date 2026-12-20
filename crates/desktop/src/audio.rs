//! Cross-platform, zero-C-build remote desktop audio output engine.
//!
//! Remote desktop sessions (RDP RDPSND and VNC QEMU Audio) feed interleaved linear
//! PCM frames into [`AudioPlayer`], which decouples the protocol thread from local
//! audio hardware via a bounded ~250 ms ring buffer and a dedicated playback worker
//! thread:
//!
//! * **Bounded latency**: when the ring buffer fills (e.g. under network jitter or a
//!   stalled output device), the oldest complete PCM frames are dropped so playback
//!   latency never grows unboundedly and the protocol loop never blocks.
//! * **Clean teardown**: muting clears the ring buffer and flushes the device
//!   immediately; stopping or dropping [`AudioPlayer`] always joins the playback
//!   thread so no audio handle or thread is leaked.
//! * **Zero C compilation / zero Linux build headers**:
//!   - macOS links the system `AudioToolbox` framework (`AudioQueue`).
//!   - Windows uses `winmm` (`waveOut`) through the workspace's `windows-sys`.
//!   - Linux dynamically loads `libpulse-simple.so.0` or `libasound.so.2` at runtime
//!     via `dlopen`, gracefully reporting [`AudioState::DeviceUnavailable`] when
//!     neither library nor an audio device is available.
//! * **Testable seam**: tests inject [`MemoryAudioSinkFactory`] or
//!   [`FailingAudioSinkFactory`] via [`AudioSinkFactory`] to exercise PCM delivery,
//!   mute, buffer overflow and degradation deterministically in headless CI.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Target ring buffer duration in milliseconds (~250 ms).
pub const RING_BUFFER_DURATION_MS: usize = 250;
/// Minimum ring buffer capacity in bytes (aligned to frame size).
const MIN_RING_BYTES: usize = 4096;
/// Maximum ring buffer capacity in bytes (aligned to frame size).
const MAX_RING_BYTES: usize = 512 * 1024;

/// Interleaved linear PCM format for remote desktop audio playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    /// Sample rate in Hz (e.g. 44_100 or 48_000).
    pub sample_rate: u32,
    /// Number of channels (`1` = mono, `2` = stereo).
    pub channels: u16,
    /// Bits per sample (`8` = unsigned PCM, `16` = signed little-endian PCM).
    pub bits_per_sample: u16,
}

impl AudioFormat {
    /// Standard 44.1 kHz, 16-bit signed little-endian stereo PCM.
    pub const DEFAULT_PCM: AudioFormat = AudioFormat {
        sample_rate: 44_100,
        channels: 2,
        bits_per_sample: 16,
    };

    /// Whether this format is a valid linear PCM configuration supported by the
    /// playback engine.
    pub const fn is_valid(self) -> bool {
        self.sample_rate >= 8_000
            && self.sample_rate <= 192_000
            && (self.channels == 1 || self.channels == 2)
            && (self.bits_per_sample == 8 || self.bits_per_sample == 16)
    }

    /// Bytes per interleaved sample frame (`channels * (bits_per_sample / 8)`).
    pub const fn bytes_per_frame(self) -> usize {
        (self.channels as usize) * ((self.bits_per_sample as usize) / 8)
    }

    /// Bytes per second of audio in this format.
    pub const fn bytes_per_second(self) -> usize {
        (self.sample_rate as usize).saturating_mul(self.bytes_per_frame())
    }

    /// Bounded ~250 ms ring buffer capacity in bytes, aligned to whole PCM frames.
    pub const fn ring_capacity_bytes(self) -> usize {
        let frame = self.bytes_per_frame();
        if frame == 0 {
            return MIN_RING_BYTES;
        }
        let target = self.bytes_per_second() * RING_BUFFER_DURATION_MS / 1000;
        let clamped = if target < MIN_RING_BYTES {
            MIN_RING_BYTES
        } else if target > MAX_RING_BYTES {
            MAX_RING_BYTES
        } else {
            target
        };
        let aligned = (clamped / frame) * frame;
        if aligned == 0 { frame } else { aligned }
    }

    /// Chunk size (~20 ms) used by the playback worker when draining the ring buffer.
    pub(crate) const fn playback_chunk_bytes(self) -> usize {
        let frame = self.bytes_per_frame();
        if frame == 0 {
            return 1024;
        }
        let target = self.bytes_per_second() / 50; // 20 ms
        let clamped = if target < 512 {
            512
        } else if target > 16 * 1024 {
            16 * 1024
        } else {
            target
        };
        let aligned = (clamped / frame) * frame;
        if aligned == 0 { frame } else { aligned }
    }
}

/// Remote desktop audio playback status reported on the session event stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioState {
    /// Remote audio redirection is disabled for this session.
    Disabled,
    /// Audio redirection is enabled and awaiting server negotiation or stream start.
    Pending,
    /// Remote audio is active and playing on the local output device.
    Playing,
    /// Remote audio is negotiated, but local output is currently muted.
    Muted,
    /// The remote server does not support audio (for example, a standard VNC server
    /// without the QEMU Audio extension). Video and input continue normally.
    UnsupportedByServer,
    /// Local audio output could not be opened or failed during playback; degraded
    /// safely to silence without interrupting the desktop session.
    DeviceUnavailable(String),
}

/// Low-level audio output backend that accepts interleaved linear PCM chunks.
///
/// Sinks are opened, driven and dropped exclusively on [`AudioPlayer`]'s playback
/// worker thread so platform device handles never cross thread boundaries.
pub trait AudioSink: Send + 'static {
    /// Writes a chunk of PCM bytes in the format the sink was opened for.
    fn write(&mut self, pcm: &[u8]) -> Result<(), String>;

    /// Immediately discards any buffered audio queued in the output device.
    fn flush(&mut self) {}
}

/// Creates a platform or test [`AudioSink`] for a negotiated [`AudioFormat`].
pub trait AudioSinkFactory: Send + Sync + 'static {
    fn open(&self, format: AudioFormat) -> Result<Box<dyn AudioSink>, String>;
}

/// Default factory that opens the host OS audio output device without C build
/// steps or compile-time Linux audio headers.
#[derive(Default)]
pub struct PlatformAudioSinkFactory;

impl AudioSinkFactory for PlatformAudioSinkFactory {
    fn open(&self, format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        if !format.is_valid() {
            return Err(format!("unsupported PCM format: {format:?}"));
        }
        platform::open_sink(format)
    }
}

pub(crate) fn default_sink_factory() -> Arc<dyn AudioSinkFactory> {
    Arc::new(PlatformAudioSinkFactory)
}

/// Fixed-capacity, frame-aligned circular PCM buffer that drops oldest frames on
/// overflow so playback latency stays bounded.
#[derive(Debug)]
pub(crate) struct PcmRingBuffer {
    buf: Vec<u8>,
    head: usize,
    len: usize,
    frame_bytes: usize,
    dropped_bytes: u64,
}

impl PcmRingBuffer {
    pub(crate) fn new(capacity_bytes: usize, frame_bytes: usize) -> Self {
        let frame_bytes = frame_bytes.max(1);
        let cap = ((capacity_bytes / frame_bytes) * frame_bytes).max(frame_bytes);
        Self {
            buf: vec![0u8; cap],
            head: 0,
            len: 0,
            frame_bytes,
            dropped_bytes: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg(test)]
    pub(crate) fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Pushes interleaved PCM bytes (truncated down to whole sample frames).
    /// Returns the number of oldest bytes discarded to stay within capacity.
    pub(crate) fn push(&mut self, data: &[u8]) -> usize {
        let usable = (data.len() / self.frame_bytes) * self.frame_bytes;
        if usable == 0 {
            return 0;
        }
        let data = &data[..usable];
        let cap = self.buf.len();
        if data.len() >= cap {
            // Keep only the newest `cap` bytes; everything previously buffered plus
            // the older prefix of `data` is discarded.
            let skip = data.len() - cap;
            let dropped = self.len + skip;
            self.dropped_bytes = self.dropped_bytes.saturating_add(dropped as u64);
            self.buf.copy_from_slice(&data[skip..]);
            self.head = 0;
            self.len = cap;
            return dropped;
        }

        let mut dropped = 0usize;
        if self.len + data.len() > cap {
            let need = (self.len + data.len()) - cap;
            // Round eviction up to whole frames to keep L/R channels and sample
            // boundaries aligned.
            let evict = need.div_ceil(self.frame_bytes) * self.frame_bytes;
            let evict = evict.min(self.len);
            self.head = (self.head + evict) % cap;
            self.len -= evict;
            self.dropped_bytes = self.dropped_bytes.saturating_add(evict as u64);
            dropped = evict;
        }

        let tail = (self.head + self.len) % cap;
        let first = (cap - tail).min(data.len());
        self.buf[tail..tail + first].copy_from_slice(&data[..first]);
        if first < data.len() {
            let rest = data.len() - first;
            self.buf[..rest].copy_from_slice(&data[first..]);
        }
        self.len += data.len();
        dropped
    }

    /// Pops up to `out.len()` bytes (aligned down to whole sample frames).
    pub(crate) fn pop(&mut self, out: &mut [u8]) -> usize {
        let max_take = (out.len() / self.frame_bytes) * self.frame_bytes;
        let take = self.len.min(max_take);
        if take == 0 {
            return 0;
        }
        let cap = self.buf.len();
        let first = (cap - self.head).min(take);
        out[..first].copy_from_slice(&self.buf[self.head..self.head + first]);
        if first < take {
            let rest = take - first;
            out[first..take].copy_from_slice(&self.buf[..rest]);
        }
        self.head = (self.head + take) % cap;
        self.len -= take;
        take
    }
}

struct RingState {
    ring: PcmRingBuffer,
    muted: bool,
    stop: bool,
    flush_requested: bool,
    device_error: Option<String>,
}

struct SharedRing {
    state: Mutex<RingState>,
    ready: Condvar,
    muted_fast: AtomicBool,
}

/// Decoupled PCM audio player with a bounded ~250 ms ring buffer and an independent
/// playback thread. Stopping or dropping joins the thread synchronously.
pub(crate) struct AudioPlayer {
    format: AudioFormat,
    shared: Arc<SharedRing>,
    worker: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    /// Opens an [`AudioSink`] on a dedicated playback thread for `format`.
    /// Returns `Err(reason)` immediately (with the worker joined) if opening fails.
    pub(crate) fn start(
        format: AudioFormat,
        factory: Arc<dyn AudioSinkFactory>,
        initial_muted: bool,
    ) -> Result<Self, String> {
        if !format.is_valid() {
            return Err(format!("invalid PCM format: {format:?}"));
        }
        let ring = PcmRingBuffer::new(format.ring_capacity_bytes(), format.bytes_per_frame());
        let shared = Arc::new(SharedRing {
            state: Mutex::new(RingState {
                ring,
                muted: initial_muted,
                stop: false,
                flush_requested: false,
                device_error: None,
            }),
            ready: Condvar::new(),
            muted_fast: AtomicBool::new(initial_muted),
        });

        let (opened_tx, opened_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let worker_shared = Arc::clone(&shared);
        let chunk_bytes = format.playback_chunk_bytes();
        let worker = thread::Builder::new()
            .name("shellune-desktop-audio".to_owned())
            .spawn(move || {
                let mut sink = match factory.open(format) {
                    Ok(sink) => {
                        let _ = opened_tx.send(Ok(()));
                        sink
                    }
                    Err(err) => {
                        let _ = opened_tx.send(Err(err));
                        return;
                    }
                };
                playback_loop(&worker_shared, sink.as_mut(), chunk_bytes);
                sink.flush();
                drop(sink);
            })
            .map_err(|err| format!("failed to spawn audio playback thread: {err}"))?;

        match opened_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                format,
                shared,
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err("audio playback thread exited before opening device".to_owned())
            }
        }
    }

    pub(crate) fn format(&self) -> AudioFormat {
        self.format
    }

    /// Enqueues PCM bytes into the bounded ring buffer without blocking on the audio
    /// device. Returns the number of oldest bytes dropped if the buffer overflowed,
    /// or `Err(reason)` if the playback sink previously failed.
    pub(crate) fn push_pcm(&self, pcm: &[u8]) -> Result<usize, String> {
        if pcm.is_empty() {
            let state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if let Some(err) = &state.device_error {
                return Err(err.clone());
            }
            return Ok(0);
        }
        if self.shared.muted_fast.load(Ordering::Acquire) {
            let state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if let Some(err) = &state.device_error {
                return Err(err.clone());
            }
            return Ok(0);
        }
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(err) = &state.device_error {
            return Err(err.clone());
        }
        if state.muted || state.stop {
            return Ok(0);
        }
        let dropped = state.ring.push(pcm);
        self.shared.ready.notify_one();
        Ok(dropped)
    }

    /// Mutes or unmutes local output immediately. Muting clears queued PCM and
    /// flushes the underlying audio device so sound stops right away.
    pub(crate) fn set_muted(&self, muted: bool) {
        self.shared.muted_fast.store(muted, Ordering::Release);
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.muted = muted;
        if muted {
            state.ring.clear();
            state.flush_requested = true;
        }
        self.shared.ready.notify_one();
    }

    /// Total number of bytes evicted by ring buffer overflow since startup.
    #[cfg(test)]
    pub(crate) fn dropped_bytes(&self) -> u64 {
        let state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.ring.dropped_bytes()
    }

    /// Stops playback and joins the worker thread synchronously.
    pub(crate) fn stop(&mut self) {
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.stop = true;
            state.ring.clear();
            self.shared.ready.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn playback_loop(shared: &SharedRing, sink: &mut dyn AudioSink, chunk_bytes: usize) {
    let mut chunk = vec![0u8; chunk_bytes];
    loop {
        let (flush, n) = {
            let mut state = shared.state.lock().unwrap_or_else(|err| err.into_inner());
            loop {
                if state.stop {
                    return;
                }
                if state.flush_requested {
                    state.flush_requested = false;
                    break (true, 0);
                }
                if !state.muted && !state.ring.is_empty() {
                    let read = state.ring.pop(&mut chunk);
                    break (false, read);
                }
                state = shared
                    .ready
                    .wait(state)
                    .unwrap_or_else(|err| err.into_inner());
            }
        };

        if flush {
            sink.flush();
            continue;
        }
        if n == 0 {
            continue;
        }
        if let Err(err) = sink.write(&chunk[..n]) {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.device_error = Some(err);
            state.ring.clear();
            return;
        }
    }
}

// ------------------------------------------------------------------ test sinks

/// Observable state recorded by [`MemoryAudioSinkFactory`].
#[derive(Clone, Debug, Default)]
pub struct MemoryAudioSinkState {
    pub opened_formats: Vec<AudioFormat>,
    pub written_bytes: Vec<u8>,
    pub flushes: usize,
    pub dropped_sinks: usize,
}

/// In-memory [`AudioSinkFactory`] for deterministic, headless testing without
/// touching local audio hardware.
pub struct MemoryAudioSinkFactory {
    state: Arc<Mutex<MemoryAudioSinkState>>,
    write_delay: Duration,
    fail_after_writes: Option<usize>,
}

impl MemoryAudioSinkFactory {
    pub fn new() -> (Self, Arc<Mutex<MemoryAudioSinkState>>) {
        let state = Arc::new(Mutex::new(MemoryAudioSinkState::default()));
        (
            Self {
                state: Arc::clone(&state),
                write_delay: Duration::ZERO,
                fail_after_writes: None,
            },
            state,
        )
    }

    pub fn with_write_delay(mut self, delay: Duration) -> Self {
        self.write_delay = delay;
        self
    }

    pub fn fail_after_writes(mut self, writes: usize) -> Self {
        self.fail_after_writes = Some(writes);
        self
    }
}

struct MemoryAudioSink {
    state: Arc<Mutex<MemoryAudioSinkState>>,
    write_delay: Duration,
    fail_after_writes: Option<usize>,
    writes: usize,
}

impl AudioSink for MemoryAudioSink {
    fn write(&mut self, pcm: &[u8]) -> Result<(), String> {
        if !self.write_delay.is_zero() {
            thread::sleep(self.write_delay);
        }
        if let Some(limit) = self.fail_after_writes
            && self.writes >= limit
        {
            return Err("simulated audio device write failure".to_owned());
        }
        self.writes += 1;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.written_bytes.extend_from_slice(pcm);
        Ok(())
    }

    fn flush(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.flushes += 1;
    }
}

impl Drop for MemoryAudioSink {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.dropped_sinks += 1;
    }
}

impl AudioSinkFactory for MemoryAudioSinkFactory {
    fn open(&self, format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.opened_formats.push(format);
        }
        Ok(Box::new(MemoryAudioSink {
            state: Arc::clone(&self.state),
            write_delay: self.write_delay,
            fail_after_writes: self.fail_after_writes,
            writes: 0,
        }))
    }
}

/// [`AudioSinkFactory`] that always fails to open, verifying graceful degradation
/// to [`AudioState::DeviceUnavailable`].
pub struct FailingAudioSinkFactory {
    reason: String,
}

impl FailingAudioSinkFactory {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl AudioSinkFactory for FailingAudioSinkFactory {
    fn open(&self, _format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        Err(self.reason.clone())
    }
}

// ------------------------------------------------------------ platform outputs

#[cfg(target_os = "macos")]
mod platform {
    use super::{AudioFormat, AudioSink};
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    type OSStatus = i32;
    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    const K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const BUFFER_COUNT: usize = 4;
    const ENQUEUE_TIMEOUT: Duration = Duration::from_secs(2);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioStreamBasicDescription {
        sample_rate: f64,
        format_id: u32,
        format_flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels_per_frame: u32,
        bits_per_channel: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct AudioQueueBuffer {
        audio_data_bytes_capacity: u32,
        audio_data: *mut c_void,
        audio_data_byte_size: u32,
        user_data: *mut c_void,
        packet_description_capacity: u32,
        packet_descriptions: *mut c_void,
        packet_description_count: u32,
    }

    type AudioQueueOutputCallback =
        unsafe extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *mut c_void,
            in_callback_run_loop_mode: *mut c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> OSStatus;

        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> OSStatus;

        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> OSStatus;

        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
        fn AudioQueueReset(in_aq: AudioQueueRef) -> OSStatus;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
    }

    struct BufferPool {
        free: Mutex<VecDeque<usize>>,
        available: Condvar,
    }

    unsafe extern "C" fn output_callback(
        user_data: *mut c_void,
        _aq: AudioQueueRef,
        buffer: AudioQueueBufferRef,
    ) {
        if user_data.is_null() || buffer.is_null() {
            return;
        }
        // SAFETY: `user_data` points to `Box<BufferPool>` kept alive until after
        // `AudioQueueDispose(queue, 1)` finishes synchronously in `Drop`.
        let pool = unsafe { &*(user_data as *const BufferPool) };
        let mut free = pool.free.lock().unwrap_or_else(|e| e.into_inner());
        free.push_back(buffer as usize);
        pool.available.notify_one();
    }

    struct AudioQueueSink {
        queue: AudioQueueRef,
        pool_ptr: *mut BufferPool,
        buffer_size: usize,
        started: bool,
    }

    // SAFETY: `AudioQueueSink` is created, used and dropped exclusively on the
    // dedicated playback worker thread inside `AudioPlayer`.
    unsafe impl Send for AudioQueueSink {}

    pub(super) fn open_sink(format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        let bytes_per_frame = format.bytes_per_frame() as u32;
        let format_flags = if format.bits_per_sample == 16 {
            K_LINEAR_PCM_FORMAT_FLAG_IS_SIGNED_INTEGER | K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED
        } else {
            K_LINEAR_PCM_FORMAT_FLAG_IS_PACKED
        };
        let desc = AudioStreamBasicDescription {
            sample_rate: f64::from(format.sample_rate),
            format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            format_flags,
            bytes_per_packet: bytes_per_frame,
            frames_per_packet: 1,
            bytes_per_frame,
            channels_per_frame: u32::from(format.channels),
            bits_per_channel: u32::from(format.bits_per_sample),
            reserved: 0,
        };

        let pool = Box::new(BufferPool {
            free: Mutex::new(VecDeque::with_capacity(BUFFER_COUNT)),
            available: Condvar::new(),
        });
        let pool_ptr = Box::into_raw(pool);
        let mut queue: AudioQueueRef = ptr::null_mut();

        // SAFETY: `desc` and `queue` are valid stack locals; `pool_ptr` remains
        // valid until after `AudioQueueDispose`.
        let status = unsafe {
            AudioQueueNewOutput(
                &desc,
                output_callback,
                pool_ptr as *mut c_void,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                &mut queue,
            )
        };
        if status != 0 || queue.is_null() {
            // SAFETY: No queue was created, so no callback can reference `pool_ptr`.
            unsafe { drop(Box::from_raw(pool_ptr)) };
            return Err(format!("AudioQueueNewOutput failed (OSStatus {status})"));
        }

        let buffer_size = format.playback_chunk_bytes().max(bytes_per_frame as usize);
        for _ in 0..BUFFER_COUNT {
            let mut buf: AudioQueueBufferRef = ptr::null_mut();
            // SAFETY: `queue` is a valid AudioQueueRef.
            let alloc_status =
                unsafe { AudioQueueAllocateBuffer(queue, buffer_size as u32, &mut buf) };
            if alloc_status != 0 || buf.is_null() {
                unsafe {
                    let _ = AudioQueueDispose(queue, 1);
                    drop(Box::from_raw(pool_ptr));
                }
                return Err(format!(
                    "AudioQueueAllocateBuffer failed (OSStatus {alloc_status})"
                ));
            }
            // SAFETY: `pool_ptr` is uniquely owned here before any buffer is enqueued.
            let pool_ref = unsafe { &*pool_ptr };
            pool_ref
                .free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(buf as usize);
        }

        Ok(Box::new(AudioQueueSink {
            queue,
            pool_ptr,
            buffer_size,
            started: false,
        }))
    }

    impl AudioSink for AudioQueueSink {
        fn write(&mut self, pcm: &[u8]) -> Result<(), String> {
            // SAFETY: `pool_ptr` stays valid for the lifetime of `self`.
            let pool = unsafe { &*self.pool_ptr };
            for chunk in pcm.chunks(self.buffer_size) {
                let deadline = Instant::now() + ENQUEUE_TIMEOUT;
                let buf_addr = {
                    let mut free = pool.free.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(addr) = free.pop_front() {
                            break addr;
                        }
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            return Err(
                                "macOS AudioQueue stalled waiting for output buffer".to_owned()
                            );
                        };
                        let (next, _) = pool
                            .available
                            .wait_timeout(free, left)
                            .unwrap_or_else(|e| e.into_inner());
                        free = next;
                    }
                };
                let buf = buf_addr as AudioQueueBufferRef;
                // SAFETY: `buf` is owned by us until `AudioQueueEnqueueBuffer` takes it,
                // and `chunk.len() <= self.buffer_size <= audio_data_bytes_capacity`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        chunk.as_ptr(),
                        (*buf).audio_data as *mut u8,
                        chunk.len(),
                    );
                    (*buf).audio_data_byte_size = chunk.len() as u32;
                }
                let enqueue_status =
                    unsafe { AudioQueueEnqueueBuffer(self.queue, buf, 0, ptr::null()) };
                if enqueue_status != 0 {
                    // Return unused buffer to the pool and report failure.
                    let mut free = pool.free.lock().unwrap_or_else(|e| e.into_inner());
                    free.push_back(buf_addr);
                    return Err(format!(
                        "AudioQueueEnqueueBuffer failed (OSStatus {enqueue_status})"
                    ));
                }
                if !self.started {
                    let start_status = unsafe { AudioQueueStart(self.queue, ptr::null()) };
                    if start_status != 0 {
                        return Err(format!("AudioQueueStart failed (OSStatus {start_status})"));
                    }
                    self.started = true;
                }
            }
            Ok(())
        }

        fn flush(&mut self) {
            // SAFETY: `self.queue` is a valid AudioQueueRef.
            unsafe {
                let _ = AudioQueueReset(self.queue);
            }
            self.started = false;
        }
    }

    impl Drop for AudioQueueSink {
        fn drop(&mut self) {
            // SAFETY: `AudioQueueStop(_, 1)` and `AudioQueueDispose(_, 1)` stop
            // synchronously and guarantee no further callbacks run before returning.
            unsafe {
                let _ = AudioQueueStop(self.queue, 1);
                let _ = AudioQueueDispose(self.queue, 1);
                drop(Box::from_raw(self.pool_ptr));
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::{AudioFormat, AudioSink};
    use std::mem::size_of;
    use std::ptr;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Media::Audio::{
        CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WHDR_DONE,
        waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
        waveOutWrite,
    };
    use windows_sys::Win32::Media::MMSYSERR_NOERROR;

    const BUFFER_COUNT: usize = 4;
    const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

    struct Slot {
        header: Box<WAVEHDR>,
        data: Vec<u8>,
        in_flight: bool,
    }

    struct WaveOutSink {
        handle: HWAVEOUT,
        slots: Vec<Slot>,
        next_slot: usize,
        buffer_size: usize,
    }

    // SAFETY: `WaveOutSink` is opened, used and dropped exclusively on the dedicated
    // playback worker thread inside `AudioPlayer`.
    unsafe impl Send for WaveOutSink {}

    pub(super) fn open_sink(format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        let block_align = format.bytes_per_frame() as u16;
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: format.channels,
            nSamplesPerSec: format.sample_rate,
            nAvgBytesPerSec: format.bytes_per_second() as u32,
            nBlockAlign: block_align,
            wBitsPerSample: format.bits_per_sample,
            cbSize: 0,
        };
        let mut handle: HWAVEOUT = ptr::null_mut();
        // SAFETY: `wfx` and `handle` are valid stack pointers; `CALLBACK_NULL`
        // registers no callback pointer.
        let res = unsafe { waveOutOpen(&mut handle, WAVE_MAPPER, &wfx, 0, 0, CALLBACK_NULL) };
        if res != MMSYSERR_NOERROR || handle.is_null() {
            return Err(format!("waveOutOpen failed (MMRESULT {res})"));
        }
        let buffer_size = format.playback_chunk_bytes().max(usize::from(block_align));
        let mut slots = Vec::with_capacity(BUFFER_COUNT);
        for _ in 0..BUFFER_COUNT {
            slots.push(Slot {
                header: Box::new(WAVEHDR::default()),
                data: vec![0u8; buffer_size],
                in_flight: false,
            });
        }
        Ok(Box::new(WaveOutSink {
            handle,
            slots,
            next_slot: 0,
            buffer_size,
        }))
    }

    impl WaveOutSink {
        fn unprepare_all(&mut self) {
            let hdr_size = size_of::<WAVEHDR>() as u32;
            for slot in &mut self.slots {
                if slot.in_flight {
                    // SAFETY: Called after `waveOutReset`, which marks all pending
                    // headers `WHDR_DONE`.
                    unsafe {
                        let _ = waveOutUnprepareHeader(self.handle, &mut *slot.header, hdr_size);
                    }
                    slot.in_flight = false;
                }
            }
        }
    }

    impl AudioSink for WaveOutSink {
        fn write(&mut self, pcm: &[u8]) -> Result<(), String> {
            let hdr_size = size_of::<WAVEHDR>() as u32;
            for chunk in pcm.chunks(self.buffer_size) {
                let deadline = Instant::now() + WRITE_TIMEOUT;
                let idx = loop {
                    let candidate = self.next_slot;
                    let slot = &self.slots[candidate];
                    if !slot.in_flight || (slot.header.dwFlags & WHDR_DONE) != 0 {
                        self.next_slot = (candidate + 1) % self.slots.len();
                        break candidate;
                    }
                    if Instant::now() >= deadline {
                        return Err("Windows waveOut stalled waiting for buffer".to_owned());
                    }
                    thread::sleep(Duration::from_millis(2));
                };

                let slot = &mut self.slots[idx];
                if slot.in_flight {
                    // SAFETY: The driver marked this header `WHDR_DONE`.
                    unsafe {
                        let _ = waveOutUnprepareHeader(self.handle, &mut *slot.header, hdr_size);
                    }
                    slot.in_flight = false;
                }

                slot.data[..chunk.len()].copy_from_slice(chunk);
                *slot.header = WAVEHDR {
                    lpData: slot.data.as_mut_ptr(),
                    dwBufferLength: chunk.len() as u32,
                    ..WAVEHDR::default()
                };
                // SAFETY: `slot.header` and `slot.data` are heap-allocated and stay
                // untouched until `WHDR_DONE` or `waveOutReset` + `waveOutUnprepareHeader`.
                let prep =
                    unsafe { waveOutPrepareHeader(self.handle, &mut *slot.header, hdr_size) };
                if prep != MMSYSERR_NOERROR {
                    return Err(format!("waveOutPrepareHeader failed (MMRESULT {prep})"));
                }
                let write_res = unsafe { waveOutWrite(self.handle, &mut *slot.header, hdr_size) };
                if write_res != MMSYSERR_NOERROR {
                    unsafe {
                        let _ = waveOutUnprepareHeader(self.handle, &mut *slot.header, hdr_size);
                    }
                    return Err(format!("waveOutWrite failed (MMRESULT {write_res})"));
                }
                slot.in_flight = true;
            }
            Ok(())
        }

        fn flush(&mut self) {
            // SAFETY: `self.handle` is a valid opened `HWAVEOUT`.
            unsafe {
                let _ = waveOutReset(self.handle);
            }
            self.unprepare_all();
        }
    }

    impl Drop for WaveOutSink {
        fn drop(&mut self) {
            self.flush();
            // SAFETY: All headers have been reset and unprepared.
            unsafe {
                let _ = waveOutClose(self.handle);
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{AudioFormat, AudioSink};
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr;

    const RTLD_NOW: c_int = 2;

    #[link(name = "dl")]
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    unsafe fn load_sym<T>(lib: *mut c_void, name: &CStr) -> Option<T> {
        // SAFETY: `lib` is a valid handle returned by `dlopen`.
        let ptr = unsafe { dlsym(lib, name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Caller specifies the exact C function pointer signature `T`.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    pub(super) fn open_sink(format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        let pulse_err = match PulseSink::open(format) {
            Ok(sink) => return Ok(Box::new(sink)),
            Err(err) => err,
        };
        let alsa_err = match AlsaSink::open(format) {
            Ok(sink) => return Ok(Box::new(sink)),
            Err(err) => err,
        };
        Err(format!(
            "no Linux audio output available (PulseAudio: {pulse_err}; ALSA: {alsa_err})"
        ))
    }

    // ---- PulseAudio Simple API (libpulse-simple.so.0) ----

    const PA_STREAM_PLAYBACK: c_int = 1;
    const PA_SAMPLE_U8: c_int = 0;
    const PA_SAMPLE_S16LE: c_int = 3;

    #[repr(C)]
    struct PaSampleSpec {
        format: c_int,
        rate: u32,
        channels: u8,
    }

    #[repr(C)]
    struct PaBufferAttr {
        maxlength: u32,
        tlength: u32,
        prebuf: u32,
        minreq: u32,
        fragsize: u32,
    }

    type PaSimpleNewFn = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const PaSampleSpec,
        *const c_void,
        *const PaBufferAttr,
        *mut c_int,
    ) -> *mut c_void;
    type PaSimpleWriteFn =
        unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
    type PaSimpleFlushFn = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
    type PaSimpleFreeFn = unsafe extern "C" fn(*mut c_void);

    struct PulseSink {
        lib: *mut c_void,
        stream: *mut c_void,
        write_fn: PaSimpleWriteFn,
        flush_fn: PaSimpleFlushFn,
        free_fn: PaSimpleFreeFn,
    }

    // SAFETY: Created, driven and dropped exclusively on `AudioPlayer`'s thread.
    unsafe impl Send for PulseSink {}

    impl PulseSink {
        fn open(format: AudioFormat) -> Result<Self, String> {
            let lib = unsafe { dlopen(c"libpulse-simple.so.0".as_ptr(), RTLD_NOW) };
            if lib.is_null() {
                return Err("libpulse-simple.so.0 not found".to_owned());
            }
            let (new_fn, write_fn, flush_fn, free_fn) = unsafe {
                match (
                    load_sym::<PaSimpleNewFn>(lib, c"pa_simple_new"),
                    load_sym::<PaSimpleWriteFn>(lib, c"pa_simple_write"),
                    load_sym::<PaSimpleFlushFn>(lib, c"pa_simple_flush"),
                    load_sym::<PaSimpleFreeFn>(lib, c"pa_simple_free"),
                ) {
                    (Some(a), Some(b), Some(c), Some(d)) => (a, b, c, d),
                    _ => {
                        let _ = dlclose(lib);
                        return Err("missing symbols in libpulse-simple.so.0".to_owned());
                    }
                }
            };

            let spec = PaSampleSpec {
                format: if format.bits_per_sample == 16 {
                    PA_SAMPLE_S16LE
                } else {
                    PA_SAMPLE_U8
                },
                rate: format.sample_rate,
                channels: format.channels as u8,
            };
            let target_bytes =
                (format.bytes_per_second() / 12).max(format.bytes_per_frame()) as u32;
            let attr = PaBufferAttr {
                maxlength: u32::MAX,
                tlength: target_bytes,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: u32::MAX,
            };
            let mut err: c_int = 0;
            let stream = unsafe {
                new_fn(
                    ptr::null(),
                    c"Shellune".as_ptr(),
                    PA_STREAM_PLAYBACK,
                    ptr::null(),
                    c"Remote Desktop Audio".as_ptr(),
                    &spec,
                    ptr::null(),
                    &attr,
                    &mut err,
                )
            };
            if stream.is_null() {
                unsafe {
                    let _ = dlclose(lib);
                }
                return Err(format!("pa_simple_new failed (code {err})"));
            }
            Ok(Self {
                lib,
                stream,
                write_fn,
                flush_fn,
                free_fn,
            })
        }
    }

    impl AudioSink for PulseSink {
        fn write(&mut self, pcm: &[u8]) -> Result<(), String> {
            let mut err: c_int = 0;
            let rc = unsafe {
                (self.write_fn)(
                    self.stream,
                    pcm.as_ptr() as *const c_void,
                    pcm.len(),
                    &mut err,
                )
            };
            if rc < 0 {
                return Err(format!("pa_simple_write failed (code {err})"));
            }
            Ok(())
        }

        fn flush(&mut self) {
            let mut err: c_int = 0;
            unsafe {
                let _ = (self.flush_fn)(self.stream, &mut err);
            }
        }
    }

    impl Drop for PulseSink {
        fn drop(&mut self) {
            unsafe {
                (self.free_fn)(self.stream);
                let _ = dlclose(self.lib);
            }
        }
    }

    // ---- ALSA PCM API (libasound.so.2) ----

    const SND_PCM_STREAM_PLAYBACK: c_int = 0;
    const SND_PCM_FORMAT_U8: c_int = 1;
    const SND_PCM_FORMAT_S16_LE: c_int = 2;
    const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;

    type SndPcmOpenFn =
        unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
    type SndPcmSetParamsFn =
        unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    type SndPcmWriteiFn = unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long;
    type SndPcmRecoverFn = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
    type SndPcmSimpleFn = unsafe extern "C" fn(*mut c_void) -> c_int;

    struct AlsaSink {
        lib: *mut c_void,
        pcm: *mut c_void,
        frame_bytes: usize,
        writei_fn: SndPcmWriteiFn,
        recover_fn: SndPcmRecoverFn,
        drop_fn: SndPcmSimpleFn,
        prepare_fn: SndPcmSimpleFn,
        close_fn: SndPcmSimpleFn,
    }

    // SAFETY: Created, driven and dropped exclusively on `AudioPlayer`'s thread.
    unsafe impl Send for AlsaSink {}

    impl AlsaSink {
        fn open(format: AudioFormat) -> Result<Self, String> {
            let lib = unsafe { dlopen(c"libasound.so.2".as_ptr(), RTLD_NOW) };
            if lib.is_null() {
                return Err("libasound.so.2 not found".to_owned());
            }
            let (open_fn, set_params_fn, writei_fn, recover_fn, drop_fn, prepare_fn, close_fn) = unsafe {
                match (
                    load_sym::<SndPcmOpenFn>(lib, c"snd_pcm_open"),
                    load_sym::<SndPcmSetParamsFn>(lib, c"snd_pcm_set_params"),
                    load_sym::<SndPcmWriteiFn>(lib, c"snd_pcm_writei"),
                    load_sym::<SndPcmRecoverFn>(lib, c"snd_pcm_recover"),
                    load_sym::<SndPcmSimpleFn>(lib, c"snd_pcm_drop"),
                    load_sym::<SndPcmSimpleFn>(lib, c"snd_pcm_prepare"),
                    load_sym::<SndPcmSimpleFn>(lib, c"snd_pcm_close"),
                ) {
                    (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f), Some(g)) => {
                        (a, b, c, d, e, f, g)
                    }
                    _ => {
                        let _ = dlclose(lib);
                        return Err("missing symbols in libasound.so.2".to_owned());
                    }
                }
            };

            let mut pcm: *mut c_void = ptr::null_mut();
            let rc = unsafe { open_fn(&mut pcm, c"default".as_ptr(), SND_PCM_STREAM_PLAYBACK, 0) };
            if rc < 0 || pcm.is_null() {
                unsafe {
                    let _ = dlclose(lib);
                }
                return Err(format!("snd_pcm_open failed (code {rc})"));
            }

            let alsa_fmt = if format.bits_per_sample == 16 {
                SND_PCM_FORMAT_S16_LE
            } else {
                SND_PCM_FORMAT_U8
            };
            let rc = unsafe {
                set_params_fn(
                    pcm,
                    alsa_fmt,
                    SND_PCM_ACCESS_RW_INTERLEAVED,
                    u32::from(format.channels),
                    format.sample_rate,
                    1,
                    100_000,
                )
            };
            if rc < 0 {
                unsafe {
                    let _ = close_fn(pcm);
                    let _ = dlclose(lib);
                }
                return Err(format!("snd_pcm_set_params failed (code {rc})"));
            }

            Ok(Self {
                lib,
                pcm,
                frame_bytes: format.bytes_per_frame(),
                writei_fn,
                recover_fn,
                drop_fn,
                prepare_fn,
                close_fn,
            })
        }
    }

    impl AudioSink for AlsaSink {
        fn write(&mut self, pcm: &[u8]) -> Result<(), String> {
            let mut offset = 0usize;
            while offset + self.frame_bytes <= pcm.len() {
                let frames = ((pcm.len() - offset) / self.frame_bytes) as c_ulong;
                let written = unsafe {
                    (self.writei_fn)(self.pcm, pcm[offset..].as_ptr() as *const c_void, frames)
                };
                if written < 0 {
                    let recovered = unsafe { (self.recover_fn)(self.pcm, written as c_int, 1) };
                    if recovered < 0 {
                        return Err(format!("snd_pcm_writei failed (code {recovered})"));
                    }
                } else if written == 0 {
                    break;
                } else {
                    offset += (written as usize) * self.frame_bytes;
                }
            }
            Ok(())
        }

        fn flush(&mut self) {
            unsafe {
                let _ = (self.drop_fn)(self.pcm);
                let _ = (self.prepare_fn)(self.pcm);
            }
        }
    }

    impl Drop for AlsaSink {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.drop_fn)(self.pcm);
                let _ = (self.close_fn)(self.pcm);
                let _ = dlclose(self.lib);
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::{AudioFormat, AudioSink};

    pub(super) fn open_sink(_format: AudioFormat) -> Result<Box<dyn AudioSink>, String> {
        Err("audio output is not supported on this platform".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_drops_oldest_complete_frames_on_overflow() {
        let mut ring = PcmRingBuffer::new(16, 4); // 4 stereo 16-bit frames
        assert_eq!(ring.capacity(), 16);
        assert_eq!(ring.push(&[1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3]), 0);
        assert_eq!(ring.len(), 12);
        // Push 2 more frames (8 bytes) -> overflows by 4 bytes (1 oldest frame).
        assert_eq!(ring.push(&[4, 4, 4, 4, 5, 5, 5, 5]), 4);
        assert_eq!(ring.len(), 16);
        assert_eq!(ring.dropped_bytes(), 4);

        let mut out = [0u8; 16];
        assert_eq!(ring.pop(&mut out), 16);
        assert_eq!(out, [2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5]);
        assert!(ring.is_empty());

        // Single push larger than capacity keeps only the newest capacity bytes.
        let big: Vec<u8> = (0u8..24).collect();
        assert_eq!(ring.push(&big), 8);
        assert_eq!(ring.pop(&mut out), 16);
        assert_eq!(&out, &big[8..24]);
    }

    #[test]
    fn audio_player_delivers_pcm_handles_mute_and_joins_on_stop() {
        let (factory, state) = MemoryAudioSinkFactory::new();
        let mut player =
            AudioPlayer::start(AudioFormat::DEFAULT_PCM, Arc::new(factory), false).expect("start");
        let pcm: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        player.push_pcm(&pcm).expect("push");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while state.lock().unwrap().written_bytes.len() < pcm.len() {
            assert!(
                std::time::Instant::now() < deadline,
                "PCM did not play in time"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state.lock().unwrap().written_bytes, pcm);

        // Muting clears queue, flushes sink, and discards new incoming frames.
        player.set_muted(true);
        player.push_pcm(&[0xAA; 256]).expect("muted push");
        thread::sleep(Duration::from_millis(20));
        assert_eq!(state.lock().unwrap().written_bytes.len(), pcm.len());
        assert!(state.lock().unwrap().flushes >= 1);

        // Unmuting resumes delivery.
        player.set_muted(false);
        let tail = [0x55u8; 128];
        player.push_pcm(&tail).expect("unmuted push");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while state.lock().unwrap().written_bytes.len() < pcm.len() + tail.len() {
            assert!(
                std::time::Instant::now() < deadline,
                "tail PCM did not play"
            );
            thread::sleep(Duration::from_millis(5));
        }

        player.stop();
        let snapshot = state.lock().unwrap();
        assert_eq!(snapshot.opened_formats, vec![AudioFormat::DEFAULT_PCM]);
        assert_eq!(
            snapshot.dropped_sinks, 1,
            "sink must be dropped when stopped"
        );
    }

    #[test]
    fn audio_player_bounded_buffer_evicts_oldest_under_backpressure() {
        let format = AudioFormat {
            sample_rate: 8_000,
            channels: 1,
            bits_per_sample: 16,
        };
        // 8 kHz * 2 B/frame * 250ms = 4000 -> clamped to MIN_RING_BYTES (4096).
        assert_eq!(format.ring_capacity_bytes(), 4096);

        let (factory, state) = MemoryAudioSinkFactory::new();
        let factory = factory.with_write_delay(Duration::from_millis(40));
        let mut player = AudioPlayer::start(format, Arc::new(factory), false).expect("start");

        // Push 16 KiB rapidly while the sink is stalled on its first write.
        for chunk_id in 0u8..16 {
            let chunk = vec![chunk_id; 1024];
            player.push_pcm(&chunk).expect("push");
        }
        assert!(
            player.dropped_bytes() > 0,
            "ring buffer must evict oldest frames instead of growing unboundedly"
        );
        player.stop();
        assert_eq!(state.lock().unwrap().dropped_sinks, 1);
    }

    #[test]
    fn audio_player_reports_device_open_and_write_failures() {
        let failing = Arc::new(FailingAudioSinkFactory::new("no audio device"));
        let err = match AudioPlayer::start(AudioFormat::DEFAULT_PCM, failing, false) {
            Ok(_) => panic!("expected open failure"),
            Err(err) => err,
        };
        assert!(err.contains("no audio device"), "{err}");

        let (factory, _state) = MemoryAudioSinkFactory::new();
        let factory = factory.fail_after_writes(0);
        let mut player =
            AudioPlayer::start(AudioFormat::DEFAULT_PCM, Arc::new(factory), false).expect("open");
        player.push_pcm(&[1, 2, 3, 4]).expect("initial push");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut saw_error = None;
        while std::time::Instant::now() < deadline {
            if let Err(err) = player.push_pcm(&[5, 6, 7, 8]) {
                saw_error = Some(err);
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            saw_error
                .as_deref()
                .is_some_and(|e| e.contains("simulated audio device write failure")),
            "expected write failure propagation, got {saw_error:?}"
        );
        player.stop();
    }
}
