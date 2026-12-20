//! One VNC attempt: the handshake, the request that produces the first frame, the
//! update loop, input and both clipboard forms.
//!
//! Short waits for incoming bytes let the worker service input and cancellation
//! while the desktop is idle. Incomplete messages stay buffered between reads.
use super::audio::{QEMU_AUDIO, VncAudio};
use super::clipboard::{self, EXTENDED_CLIPBOARD, Extended};
use super::handshake::{self, Opened, Transport};
use super::wire::{Incoming, Message, Rect};
use super::{Command, Config, Ended};
use crate::control::{Control, Emit, publish};
use crate::input::Receiver;
use crate::{ClipboardKind, Event, Failure, MAX_FRAME_BYTES, Notice, State};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

/// One read wait once the desktop is up: the loop returns to its cancellation
/// check after each, and a partial message stays buffered.
const IDLE_WAIT: Duration = Duration::from_secs(1);
/// The decoder retains an incomplete tile or pixel band across reads.
const CHUNK: usize = 32 * 1024;

/// Runs one attempt, retrying once if the server drops an established session,
/// plus at most one clean fallback reconnect if an optimistic QEMU Audio probe
/// is rejected before the first frame arrives.
pub(super) fn run(
    config: &Config,
    emit: &Emit,
    control: &Arc<Control>,
    commands: Receiver<Command>,
) {
    let mut audio_unsupported = false;
    let mut audio_muted = config.audio_muted;
    let mut attempt: u8 = 1;
    loop {
        if control.cancelled() {
            // A cancel that arrives before the worker starts still ends the attempt,
            // and the host must see that it did.
            publish(emit, control, &State::Closed, Failure::None, "cancelled");
            return;
        }
        match handshake::open(config, emit, control) {
            Ok(opened) => {
                let mut session =
                    Session::new(opened, config, emit, audio_unsupported, audio_muted);
                let outcome = session.run(control, &commands);
                audio_muted = session.audio.is_muted();
                match outcome {
                    Ok(()) => {
                        publish(emit, control, &State::Closed, Failure::None, "");
                        return;
                    }
                    Err(ended) => {
                        if control.cancelled() {
                            publish(emit, control, &State::Closed, Failure::None, "");
                            return;
                        }
                        if ended.audio_probe_rejected && !audio_unsupported {
                            super::trace(
                                "server closed during QEMU Audio probe; reconnecting without audio",
                            );
                            audio_unsupported = true;
                            continue;
                        }
                        if attempt < super::ATTEMPTS && ended.reconnect {
                            attempt += 1;
                            commands.disconnect();
                            publish(
                                emit,
                                control,
                                &State::Connecting,
                                Failure::None,
                                "the session dropped; reconnecting",
                            );
                            continue;
                        }
                        publish(
                            emit,
                            control,
                            &State::Failed(ended.failure),
                            ended.failure,
                            &ended.reason,
                        );
                        return;
                    }
                }
            }
            Err(ended) => {
                super::trace(&format!(
                    "attempt failed: {:?} {}",
                    ended.failure, ended.reason
                ));
                if control.cancelled() {
                    publish(emit, control, &State::Closed, Failure::None, "");
                    return;
                }
                publish(
                    emit,
                    control,
                    &State::Failed(ended.failure),
                    ended.failure,
                    &ended.reason,
                );
                return;
            }
        }
    }
}

/// The pixels the server has described, kept so a CopyRect can copy from them.
struct Desktop {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

impl Desktop {
    fn new(width: u16, height: u16) -> Desktop {
        Desktop {
            width,
            height,
            pixels: vec![0; usize::from(width) * usize::from(height) * 4],
        }
    }

    fn resize(&mut self, width: u16, height: u16, preserve_pixels: bool) -> Result<bool, String> {
        if (width, height) == (self.width, self.height) {
            return Ok(false);
        }
        let bytes = u64::from(width) * u64::from(height) * 4;
        if width == 0 || height == 0 || bytes > MAX_FRAME_BYTES as u64 {
            return Err(format!(
                "the server resized the desktop to {width}x{height}, past the {MAX_FRAME_BYTES} byte bound"
            ));
        }
        if preserve_pixels {
            crate::resize_bgra(
                &mut self.pixels,
                (usize::from(self.width), usize::from(self.height)),
                (usize::from(width), usize::from(height)),
            );
        } else {
            self.pixels = vec![0; bytes as usize];
        }
        self.width = width;
        self.height = height;
        Ok(true)
    }

    fn stride(&self) -> usize {
        usize::from(self.width) * 4
    }

    /// Applies one rectangle and returns the frame event it produced, if any.
    fn apply(&mut self, rect: Rect) -> Result<Option<Event>, String> {
        match rect {
            Rect::Resize { width, height } => {
                self.resize(width, height, false)?;
                Ok(None)
            }
            Rect::Raw {
                x,
                y,
                width,
                height,
                pixels,
            } => {
                let (x, y, width, height) = self.place(x, y, width, height)?;
                let stride = self.stride();
                let row = usize::from(width) * 4;
                for line in 0..usize::from(height) {
                    let at = (usize::from(y) + line) * stride + usize::from(x) * 4;
                    let from = line * row;
                    self.pixels[at..at + row].copy_from_slice(&pixels[from..from + row]);
                }
                Ok(Some(self.frame(x, y, width, height, pixels)))
            }
            Rect::Copy {
                x,
                y,
                width,
                height,
                source_x,
                source_y,
            } => {
                let (x, y, width, height) = self.place(x, y, width, height)?;
                let (source_x, source_y, _, _) = self.place(source_x, source_y, width, height)?;
                let stride = self.stride();
                let row = usize::from(width) * 4;
                // The source is read whole first: the regions may overlap.
                let mut patch = Vec::with_capacity(row * usize::from(height));
                for line in 0..usize::from(height) {
                    let at = (usize::from(source_y) + line) * stride + usize::from(source_x) * 4;
                    patch.extend_from_slice(&self.pixels[at..at + row]);
                }
                for line in 0..usize::from(height) {
                    let at = (usize::from(y) + line) * stride + usize::from(x) * 4;
                    let from = line * row;
                    self.pixels[at..at + row].copy_from_slice(&patch[from..from + row]);
                }
                Ok(Some(self.frame(x, y, width, height, patch)))
            }
        }
    }

    /// Refuses a rectangle the server placed outside the desktop it described.
    fn place(
        &self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    ) -> Result<(u16, u16, u16, u16), String> {
        let right = u32::from(x) + u32::from(width);
        let bottom = u32::from(y) + u32::from(height);
        if width == 0
            || height == 0
            || right > u32::from(self.width)
            || bottom > u32::from(self.height)
        {
            return Err(format!(
                "the server sent a {width}x{height} rectangle at {x},{y} outside its {}x{} desktop",
                self.width, self.height
            ));
        }
        Ok((x, y, width, height))
    }

    fn frame(&self, x: u16, y: u16, width: u16, height: u16, pixels: Vec<u8>) -> Event {
        Event::Frame {
            x: i32::from(x),
            y: i32::from(y),
            width: i32::from(width),
            height: i32::from(height),
            desktop_width: u32::from(self.width),
            desktop_height: u32::from(self.height),
            stride: u32::from(width) * 4,
            pixels,
        }
    }
}

/// What one session did, for the trace line: how many bytes it read, how many
/// server messages it decoded and how many frame events it emitted.
#[derive(Default)]
struct Stats {
    bytes: u64,
    messages: u64,
    frames: u64,
    started: Option<std::time::Instant>,
}

struct Session {
    transport: Transport,
    incoming: Incoming,
    desktop: Desktop,
    emit: Emit,
    clipboard: bool,
    /// Whether the server speaks the extended clipboard and can carry text.
    extended: bool,
    clipboard_flags: u32,
    auto_text_limit: u32,
    local_text: Option<Vec<u8>>,
    /// None until the server acknowledges the extension, then the subscribed area.
    continuous: Option<(u16, u16)>,
    continuous_announced: bool,
    prefetched_region: Option<(u16, u16)>,
    screen: Option<(u32, u32)>,
    desired_size: Option<(u16, u16)>,
    resize_after: std::time::Instant,
    resizing: bool,
    legacy_refresh: bool,
    /// The Latin-1 notice is said once per session.
    latin1_reported: bool,
    audio: VncAudio,
    /// True while we sent an optimistic QEMU Audio probe (`-259` + `255/1`)
    /// ahead of the initial `FramebufferUpdateRequest` and have not yet seen
    /// a pixel frame or QEMU Audio message confirming the server survived it.
    probing_audio: bool,
    /// Pointer shape received while `probing_audio` is still true, flushed
    /// right after `State::Connected` is published.
    pending_pointer: Option<crate::PointerShape>,
    stats: Stats,
}

impl Session {
    fn new(
        opened: Opened,
        config: &Config,
        emit: &Emit,
        audio_unsupported: bool,
        audio_muted: bool,
    ) -> Session {
        let audio = VncAudio::new(
            config.audio,
            audio_muted,
            audio_unsupported,
            Arc::clone(emit),
            Arc::clone(&config.audio_sink_factory),
        );
        let probing_audio = audio.should_probe();
        Session {
            transport: opened.transport,
            incoming: Incoming::default(),
            desktop: Desktop::new(opened.width, opened.height),
            emit: Arc::clone(emit),
            clipboard: config.clipboard,
            extended: false,
            clipboard_flags: 0,
            auto_text_limit: 0,
            local_text: None,
            continuous: None,
            continuous_announced: false,
            prefetched_region: None,
            screen: None,
            desired_size: Some((config.width, config.height)),
            resize_after: std::time::Instant::now(),
            resizing: false,
            legacy_refresh: false,
            latin1_reported: false,
            audio,
            probing_audio,
            pending_pointer: None,
            stats: Stats::default(),
        }
    }

    fn run(&mut self, control: &Arc<Control>, commands: &Receiver<Command>) -> Result<(), Ended> {
        self.stats.started = Some(std::time::Instant::now());
        let outcome = self.pump(control, commands);
        if let Some(started) = self.stats.started {
            super::trace(&format!(
                "session stats bytes={} messages={} frames={} elapsed_ms={}",
                self.stats.bytes,
                self.stats.messages,
                self.stats.frames,
                started.elapsed().as_millis()
            ));
        }
        outcome
    }

    fn pump(&mut self, control: &Arc<Control>, commands: &Receiver<Command>) -> Result<(), Ended> {
        let result = self.pump_inner(control, commands);
        match result {
            Ok(()) => Ok(()),
            Err(mut ended) => {
                if self.probing_audio && !control.cancelled() && ended.reconnect {
                    ended.audio_probe_rejected = true;
                }
                Err(ended)
            }
        }
    }

    fn pump_inner(
        &mut self,
        control: &Arc<Control>,
        commands: &Receiver<Command>,
    ) -> Result<(), Ended> {
        let poller = self.transport.poll_reads_every(IDLE_WAIT)?;
        commands.wake_on_input(poller);
        control.wake_on_cancel(poller);
        self.configure()?;
        if !self.probing_audio {
            publish(&self.emit, control, &State::Connected, Failure::None, "");
            if self.audio.is_unsupported() {
                self.audio.report_unsupported();
            }
        }
        let mut chunk = vec![0u8; CHUNK];
        loop {
            if control.cancelled() {
                let wire = self.audio.shutdown();
                let _ = self.send(&wire);
                return Err(Ended::new(Failure::Cancelled, "cancelled"));
            }
            self.drain(commands)?;
            self.resize_if_ready()?;
            let wait = if self.desired_size.is_some() && self.screen.is_some() && !self.resizing {
                self.resize_after
                    .saturating_duration_since(std::time::Instant::now())
                    .min(IDLE_WAIT)
            } else {
                IDLE_WAIT
            };
            self.transport.poll_reads_every(wait)?;
            match self.transport.read_update(&mut chunk) {
                Ok(0) => {
                    super::trace("server closed the connection");
                    return Err(Ended::new(
                        Failure::RemoteClosed,
                        "the VNC server closed the session",
                    ));
                }
                Ok(read) => {
                    self.stats.bytes += read as u64;
                    self.incoming.push(&chunk[..read]);
                    self.messages(control, commands)?;
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(Ended::io(error, Failure::Io)),
            }
        }
    }

    fn confirm_audio_probe(&mut self, control: &Control) -> Result<(), Ended> {
        if !self.probing_audio {
            return Ok(());
        }
        self.probing_audio = false;
        publish(&self.emit, control, &State::Connected, Failure::None, "");
        let wire = self.audio.confirm_negotiated();
        self.send(&wire)?;
        if let Some(shape) = self.pending_pointer.take() {
            (self.emit)(Event::Pointer(shape));
        }
        Ok(())
    }

    /// The pixel format, the encodings and the first full request. A server sends
    /// nothing until it is asked, so this is what makes a frame arrive.
    fn configure(&mut self) -> Result<(), Ended> {
        // 32bpp, depth 24, little endian, true colour, red at 16, green at 8,
        // blue at 0: the BGRA bytes the pane draws and every other backend emits.
        let mut format = vec![0u8, 0, 0, 0];
        format.extend_from_slice(&[32, 24, 0, 1]);
        for maximum in [255u16; 3] {
            format.extend_from_slice(&maximum.to_be_bytes());
        }
        for shift in [16u8, 8, 0] {
            format.push(shift);
        }
        format.extend_from_slice(&[0, 0, 0]);

        // Only encodings this client decodes are requested. ZRLE compresses tiles across updates;
        // peers without it can select Hextile. Raw stays in the list so a
        // server that supports nothing else still has a way to answer.
        let mut encodings: Vec<i32> = vec![
            16,
            5,
            0,
            1,
            -308,
            -223,
            -224,
            super::wire::RICH_CURSOR,
            -312,
            -313,
        ];
        if self.clipboard {
            encodings.push(EXTENDED_CLIPBOARD);
        }
        if self.audio.should_probe() {
            encodings.push(QEMU_AUDIO);
        }
        let mut request = vec![2u8, 0];
        request.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
        for encoding in encodings {
            request.extend_from_slice(&encoding.to_be_bytes());
        }
        format.extend_from_slice(&request);
        if self.audio.should_probe() {
            // Send QEMU Audio SetFormat + Enable/Disable ahead of the initial
            // FramebufferUpdateRequest. QEMU-compatible servers parse 255/1 and
            // answer the update request; non-audio servers close on 255/1 before
            // sending a frame, triggering the single-shot audio-off fallback.
            format.extend_from_slice(&self.audio.begin_probe());
        }
        format.extend_from_slice(&self.region_request_bytes(3, false));
        self.send(&format)
    }

    fn request(&mut self, incremental: bool) -> Result<(), Ended> {
        self.request_region(3, incremental)
    }

    fn request_region(&mut self, kind: u8, enabled: bool) -> Result<(), Ended> {
        self.send(&self.region_request_bytes(kind, enabled))
    }

    fn region_request_bytes(&self, kind: u8, enabled: bool) -> [u8; 10] {
        let [wh, wl] = self.desktop.width.to_be_bytes();
        let [hh, hl] = self.desktop.height.to_be_bytes();
        [kind, u8::from(enabled), 0, 0, 0, 0, wh, wl, hh, hl]
    }

    /// Applies every queued input or clipboard command before the next read.
    fn drain(&mut self, commands: &Receiver<Command>) -> Result<(), Ended> {
        let mut input = Vec::new();
        for _ in 0..64 {
            match commands.pop() {
                Some(Command::Key { keysym, down }) => {
                    if keysym != 0 {
                        input.extend_from_slice(&[4, u8::from(down), 0, 0]);
                        input.extend_from_slice(&keysym.to_be_bytes());
                    }
                }
                Some(Command::Pointer { x, y, buttons }) => {
                    Self::append_pointer(&mut input, x, y, buttons)
                }
                Some(Command::Resize(w, h)) if self.desired_size != Some((w, h)) => {
                    self.desired_size = Some((w, h));
                    self.resize_after = std::time::Instant::now() + Duration::from_millis(200);
                }
                Some(Command::Resize(..)) => {}
                Some(Command::Clipboard(entries)) => {
                    self.send(&input)?;
                    input.clear();
                    self.offer(&entries)?;
                }
                Some(Command::SetAudioMuted(muted)) => {
                    self.send(&input)?;
                    input.clear();
                    let wire = self.audio.set_muted(muted);
                    self.send(&wire)?;
                }
                None => return self.send(&input),
            }
        }
        commands.wake_if_pending();
        self.send(&input)
    }

    /// Publishes available pixel bands and requests the next update at the end.
    fn messages(&mut self, control: &Control, commands: &Receiver<Command>) -> Result<(), Ended> {
        let mut serviced = std::time::Instant::now();
        loop {
            // A single compressed read may contain a whole desktop's worth of tiles.
            if serviced.elapsed() >= Duration::from_millis(4) {
                if control.cancelled() {
                    return Err(Ended::new(Failure::Cancelled, "cancelled"));
                }
                self.drain(commands)?;
                serviced = std::time::Instant::now();
            }
            let message = self
                .incoming
                .take()
                .map_err(|reason| Ended::new(Failure::ProtocolFailure, reason))?;
            let Some(message) = message else {
                return Ok(());
            };
            if !matches!(message, Message::Rectangle(_)) {
                self.stats.messages += 1;
            }
            match message {
                Message::Layout {
                    width,
                    height,
                    reason,
                    result,
                    screen,
                } => {
                    if reason == 1 {
                        self.resizing = false;
                        if result != 0 {
                            super::trace(&format!("desktop resize returned status {result}"));
                            continue;
                        }
                    }
                    self.screen = screen;
                    let retained = (
                        u32::from(self.desktop.width.min(width)),
                        u32::from(self.desktop.height.min(height)),
                    );
                    let changed = self
                        .desktop
                        .resize(width, height, true)
                        .map_err(|e| Ended::new(Failure::ProtocolFailure, e))?;
                    if changed && self.stats.frames != 0 {
                        (self.emit)(Event::FrameResize {
                            width: u32::from(width),
                            height: u32::from(height),
                            retained,
                        });
                    }
                }
                Message::Rectangle(rect) => {
                    if let Rect::Resize { width, height } = &rect
                        && (*width, *height) != (self.desktop.width, self.desktop.height)
                    {
                        self.legacy_refresh = true;
                    }
                    if let Some(event) = self
                        .desktop
                        .apply(rect)
                        .map_err(|reason| Ended::new(Failure::ProtocolFailure, reason))?
                    {
                        if self.probing_audio {
                            self.confirm_audio_probe(control)?;
                        }
                        if self.stats.frames == 0 {
                            commands.resume();
                        }
                        self.stats.frames += 1;
                        (self.emit)(event);
                        // Let the next request travel while the rest of this
                        // update arrives. Continuous peers already push updates.
                        if self.continuous.is_none()
                            && self.prefetched_region.is_none()
                            && !self.legacy_refresh
                        {
                            self.request(true)?;
                            self.prefetched_region =
                                Some((self.desktop.width, self.desktop.height));
                        }
                    }
                }
                Message::Pointer(shape) => {
                    if self.probing_audio {
                        self.pending_pointer = Some(shape);
                    } else {
                        (self.emit)(Event::Pointer(shape));
                    }
                }
                Message::UpdateEnd => {
                    self.resize_if_ready()?;
                    let size = (self.desktop.width, self.desktop.height);
                    // A full request can elicit another ExtendedDesktopSize
                    // update instead of pixels. Use the new area for the next
                    // incremental request or continuous subscription.
                    let full = std::mem::take(&mut self.legacy_refresh);
                    if self.continuous.is_some_and(|region| region != size) {
                        self.request_region(150, true)?;
                        self.continuous = Some(size);
                    }
                    let prefetched = self.prefetched_region.take();
                    if full || (self.continuous.is_none() && prefetched != Some(size)) {
                        self.request(!full)?;
                    }
                }
                Message::EndContinuous if !self.continuous_announced => {
                    self.continuous_announced = true;
                    self.request_region(150, true)?;
                    self.continuous = Some((self.desktop.width, self.desktop.height));
                }
                Message::EndContinuous => {
                    self.continuous = None;
                    self.request(true)?;
                }
                Message::Fence { flags, payload } => {
                    if flags & 0x8000_0000 != 0 {
                        // The single decoder processes messages in wire order,
                        // so BlockBefore and BlockAfter are already satisfied.
                        let mut reply = vec![248, 0, 0, 0];
                        reply.extend_from_slice(&(flags & 3).to_be_bytes());
                        reply.push(payload.len() as u8);
                        reply.extend_from_slice(&payload);
                        self.send(&reply)?;
                    }
                }
                Message::CutText(bytes) => {
                    super::trace(&format!("classic cut text of {} bytes", bytes.len()));
                    if self.clipboard {
                        self.local_text = None;
                        clipboard::deliver(&self.emit, clipboard::classic(&bytes));
                    }
                }
                Message::ExtendedCutText(payload) => {
                    super::trace(&format!("extended cut text of {} bytes", payload.len()));
                    if !self.clipboard {
                        continue;
                    }
                    match clipboard::parse_extended(&payload) {
                        Some(Extended::Caps { flags, text_limit }) => {
                            self.extended = flags & clipboard::EXT_TEXT != 0;
                            self.clipboard_flags = flags;
                            self.auto_text_limit = text_limit;
                            let mut caps = (clipboard::EXT_CAPS
                                | clipboard::EXT_TEXT
                                | clipboard::EXT_NOTIFY
                                | clipboard::EXT_PEEK
                                | clipboard::EXT_REQUEST
                                | clipboard::EXT_PROVIDE)
                                .to_be_bytes()
                                .to_vec();
                            caps.extend_from_slice(
                                &((crate::MAX_CLIPBOARD_TEXT_BYTES + 1) as u32).to_be_bytes(),
                            );
                            self.cut_text_extended(&caps)?;
                        }
                        Some(Extended::Notify(has_text)) => {
                            self.local_text = None;
                            if has_text && self.clipboard_flags & clipboard::EXT_REQUEST != 0 {
                                self.cut_text_extended(
                                    &(clipboard::EXT_REQUEST | clipboard::EXT_TEXT).to_be_bytes(),
                                )?;
                            }
                        }
                        Some(Extended::Request) => self.provide_local_text()?,
                        Some(Extended::Peek)
                            if self.clipboard_flags & clipboard::EXT_NOTIFY != 0 =>
                        {
                            let format = if self.local_text.is_some() {
                                clipboard::EXT_TEXT
                            } else {
                                0
                            };
                            self.cut_text_extended(
                                &(clipboard::EXT_NOTIFY | format).to_be_bytes(),
                            )?;
                        }
                        Some(Extended::Text(text)) => {
                            self.local_text = None;
                            self.extended = true;
                            clipboard::deliver(&self.emit, text);
                        }
                        Some(Extended::Other | Extended::Peek) => {}
                        None => super::trace("an extended cut text did not decode"),
                    }
                }
                Message::QemuAudioAck => {
                    if self.probing_audio {
                        self.confirm_audio_probe(control)?;
                    } else {
                        let wire = self.audio.confirm_negotiated();
                        self.send(&wire)?;
                    }
                }
                Message::QemuAudio(event) => {
                    if self.probing_audio {
                        self.confirm_audio_probe(control)?;
                    }
                    let wire = self.audio.on_event(event);
                    self.send(&wire)?;
                }
                Message::Bell | Message::Ignored => {}
            }
        }
    }

    fn resize_if_ready(&mut self) -> Result<(), Ended> {
        let (Some((id, flags)), Some((w, h))) = (self.screen, self.desired_size) else {
            return Ok(());
        };
        if self.resizing || std::time::Instant::now() < self.resize_after {
            return Ok(());
        }
        self.desired_size = None;
        if (self.desktop.width, self.desktop.height) == (w, h) {
            return Ok(());
        }
        let mut packet = [0; 24];
        packet[0] = 251;
        packet[2..4].copy_from_slice(&w.to_be_bytes());
        packet[4..6].copy_from_slice(&h.to_be_bytes());
        packet[6] = 1;
        packet[8..12].copy_from_slice(&id.to_be_bytes());
        packet.copy_within(2..6, 16);
        packet[20..24].copy_from_slice(&flags.to_be_bytes());
        self.send(&packet)?;
        self.resizing = true;
        Ok(())
    }

    /// RFB buttons 4–7 are momentary wheel presses, each followed by a release.
    fn append_pointer(messages: &mut Vec<u8>, x: u16, y: u16, buttons: u32) {
        let held = (buttons & 7) as u8;
        let [xh, xl] = x.to_be_bytes();
        let [yh, yl] = y.to_be_bytes();
        let event = |mask| [5, mask, xh, xl, yh, yl];
        if buttons & 0x78 == 0 {
            messages.extend_from_slice(&event(held));
            return;
        }
        for bit in [8, 16, 32, 64] {
            if buttons & u32::from(bit) != 0 {
                messages.extend_from_slice(&event(held | bit));
                messages.extend_from_slice(&event(held));
            }
        }
    }

    fn offer(&mut self, entries: &[crate::ClipboardEntry]) -> Result<(), Ended> {
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.kind == ClipboardKind::Text)
        else {
            return Ok(());
        };
        let text = String::from_utf8_lossy(&entry.bytes).into_owned();
        if self.extended {
            self.local_text = Some(entry.bytes.clone());
            if text.len() < self.auto_text_limit as usize
                && self.clipboard_flags & clipboard::EXT_PROVIDE != 0
            {
                self.provide_local_text()?;
            } else if self.clipboard_flags & clipboard::EXT_NOTIFY != 0 {
                self.cut_text_extended(
                    &(clipboard::EXT_NOTIFY | clipboard::EXT_TEXT).to_be_bytes(),
                )?;
            } else if self.clipboard_flags == 0 {
                // Older peers may send Provide without sending capabilities first.
                self.provide_local_text()?;
            }
            return Ok(());
        }
        // Plain cut text is Latin-1. Text that does not fit is not sent at all: a
        // server would otherwise paste mojibake.
        match clipboard::utf8_to_latin1(text.as_bytes()) {
            Some(bytes) => self.cut_text(&bytes),
            None => {
                if !self.latin1_reported {
                    self.latin1_reported = true;
                    (self.emit)(Event::Notice {
                        notice: Notice::ClipboardLatin1Only,
                    });
                }
                Ok(())
            }
        }
    }

    fn provide_local_text(&mut self) -> Result<(), Ended> {
        if let Some(text) = self.local_text.as_deref() {
            let payload = clipboard::provide(text).map_err(|e| Ended::io(e, Failure::Io))?;
            self.cut_text_extended(&payload)?;
        }
        Ok(())
    }

    fn cut_text(&mut self, bytes: &[u8]) -> Result<(), Ended> {
        let mut message = vec![6u8, 0, 0, 0];
        message.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
        message.extend_from_slice(bytes);
        self.send(&message)
    }

    fn cut_text_extended(&mut self, payload: &[u8]) -> Result<(), Ended> {
        let mut message = vec![6u8, 0, 0, 0];
        message.extend_from_slice(&(-(payload.len() as i32)).to_be_bytes());
        message.extend_from_slice(payload);
        self.send(&message)
    }

    fn send(&mut self, message: &[u8]) -> Result<(), Ended> {
        if message.is_empty() {
            return Ok(());
        }
        if std::env::var_os("SHELLUNE_VNC_TRACE").is_some() {
            eprintln!(
                "vnc trace: send type={} bytes={}",
                message[0],
                message.len()
            );
        }
        self.transport
            .write_all(message)
            .and_then(|()| self.transport.flush())
            .map_err(|error| Ended::io(error, Failure::Io))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> Desktop {
        Desktop::new(4, 3)
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_raw_rectangle_is_copied_into_the_desktop_and_emitted() {
        let mut desktop = desktop();
        let pixels = vec![7u8; 2 * 4];
        let event = desktop
            .apply(Rect::Raw {
                x: 1,
                y: 2,
                width: 2,
                height: 1,
                pixels,
            })
            .expect("applied")
            .expect("a frame");
        let Event::Frame {
            x,
            y,
            width,
            height,
            stride,
            pixels,
            desktop_width,
            ..
        } = event
        else {
            panic!("a frame");
        };
        assert_eq!((x, y, width, height), (1, 2, 2, 1));
        assert_eq!(stride, 8);
        assert_eq!(desktop_width, 4);
        assert_eq!(pixels, vec![7u8; 8]);
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_copy_rectangle_reads_before_it_writes() {
        let mut desktop = desktop();
        let mut pixels = vec![0u8; 2 * 4];
        pixels[..4].copy_from_slice(&[1, 2, 3, 4]);
        pixels[4..].copy_from_slice(&[5, 6, 7, 8]);
        desktop
            .apply(Rect::Raw {
                x: 0,
                y: 0,
                width: 2,
                height: 1,
                pixels,
            })
            .expect("applied");
        desktop
            .apply(Rect::Copy {
                x: 1,
                y: 0,
                width: 2,
                height: 1,
                source_x: 0,
                source_y: 0,
            })
            .expect("applied");
        assert_eq!(&desktop.pixels[4..12], &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_rectangle_outside_the_desktop_is_refused() {
        let mut desktop = desktop();
        let error = desktop
            .apply(Rect::Raw {
                x: 3,
                y: 0,
                width: 2,
                height: 1,
                pixels: vec![0; 8],
            })
            .expect_err("outside the desktop");
        assert!(error.contains("outside"), "{error}");
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn a_resize_replaces_the_buffer_and_is_bounded() {
        let mut desktop = desktop();
        desktop
            .apply(Rect::Resize {
                width: 8,
                height: 6,
            })
            .expect("resized");
        assert_eq!(desktop.pixels.len(), 8 * 6 * 4);
        assert!(desktop.resize(0, 6, false).is_err());
    }

    #[test]
    #[ignore = "opt-in RDP/VNC test"]
    fn an_extended_resize_restrides_retained_pixels_and_clears_new_space() {
        let mut desktop = desktop();
        for (index, pixel) in desktop.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel.fill((index + 1) as u8);
        }
        desktop.resize(2, 4, true).expect("narrower and taller");
        assert_eq!(
            desktop.pixels.as_chunks::<4>().0,
            [1, 2, 5, 6, 9, 10, 0, 0].map(|value| [value; 4])
        );
        desktop.resize(5, 2, true).expect("wider and shorter");
        assert_eq!(
            desktop.pixels.as_chunks::<4>().0,
            [1, 2, 0, 0, 0, 5, 6, 0, 0, 0].map(|value| [value; 4])
        );
    }
}
