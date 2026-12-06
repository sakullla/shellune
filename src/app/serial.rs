//! Serial sessions in the shell: what a saved device becomes when a pane opens it
//! (R17, R18, R21).
//!
//! The backend is `shellune_serial`: it lists ports, validates the line settings,
//! opens the device and runs the reader and writer threads. This module is the layer
//! between it and the window, and it holds only the decisions a window makes:
//!
//! * [`SerialTarget`] - a saved [`ConnectionRecord`] turned into the settings a device
//!   is really opened with, so the form, the record and the port never disagree;
//! * [`NewlineFormat`] - what the Return key sends. It changes the bytes the user
//!   sends and nothing else: what the device returns is never rewritten;
//! * [`SerialLink`] - one open device as a terminal pane drives it, including the
//!   local echo, the send queue refusing bytes and the loss a driver reports;
//! * [`PortScan`] and [`DeviceChoice`] - the port list, its two empty situations (the
//!   list could not be read, and the machine has no ports) and the exact-name rule a
//!   saved device is matched by on a reconnect.
//!
//! Two rules run through all of it. A serial session is a character terminal and
//! nothing else - no file view, no batch, no forwarding, no X11 - and the capability
//! set in `shellune_core` is what enforces that, not a hidden button. And nothing here
//! presents a device it did not open: [`SerialTarget`] is a description, and a pane is
//! live only while a [`SerialLink`] holds an open port.

use shellune_core::{ConnectionRecord, SerialFlow, SerialNewline, SerialParity, SerialStopBits};
use shellune_serial::{
    CloseOutcome, DataBits, FlowControl, ModemStatus, Parity, PortInfo, SerialCause, SerialConfig,
    SerialError, SerialEvent, SerialSession, StopBits, list_ports,
};

use crate::app::copy::{self, Locale};
use crate::app::theme::Tone;

/// A saved serial connection, as a device is opened from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SerialTarget {
    device: String,
    config: SerialConfig,
    local_echo: bool,
    newline: NewlineFormat,
}

impl SerialTarget {
    /// Reads a saved record into the settings a port is opened with (R21).
    ///
    /// Returns `None` for a record of another protocol: a serial session cannot be
    /// started from an SSH, RDP or VNC record, and answering with a made-up target
    /// would open a device the user never chose.
    #[must_use]
    pub fn of_record(record: &ConnectionRecord) -> Option<Self> {
        let ConnectionRecord::Serial(saved) = record else {
            return None;
        };
        Some(Self {
            device: saved.device().to_owned(),
            config: config_of(saved),
            local_echo: saved.local_echo(),
            newline: NewlineFormat::from(saved.newline()),
        })
    }

    /// Returns a copy targeting a different device path while keeping line settings.
    #[must_use]
    pub fn with_device(&self, device: impl Into<String>) -> Self {
        Self {
            device: device.into(),
            config: self.config,
            local_echo: self.local_echo,
            newline: self.newline,
        }
    }

    /// Returns a copy with an updated baud rate while keeping device and framing (R11).
    #[must_use]
    pub fn with_baud(&self, baud: u32) -> Self {
        Self {
            device: self.device.clone(),
            config: SerialConfig::new(
                baud,
                self.config.data_bits(),
                self.config.parity(),
                self.config.stop_bits(),
                self.config.flow(),
            ),
            local_echo: self.local_echo,
            newline: self.newline,
        }
    }

    /// Compact summary of the active line settings (e.g. `115200 8N1`).
    #[must_use]
    pub fn settings_summary(&self) -> String {
        format!(
            "{} {}{}{}",
            self.config.baud(),
            self.config.data_bits().label(),
            self.config.parity().label(),
            self.config.stop_bits().label(),
        )
    }

    /// The device exactly as the platform spells it, which is what is opened.
    #[must_use]
    pub fn device(&self) -> &str {
        &self.device
    }

    /// The line settings the port is opened with.
    #[must_use]
    pub fn config(&self) -> &SerialConfig {
        &self.config
    }

    /// Whether what the user types is echoed locally as well as sent.
    #[must_use]
    pub fn local_echo(&self) -> bool {
        self.local_echo
    }

    /// The saved newline mode for this serial connection.
    #[must_use]
    pub fn newline(&self) -> NewlineFormat {
        self.newline
    }
}

/// Maps a saved record frame onto the backend own types.
///
/// The two enums are deliberately separate: `shellune-core` stores what a user chose
/// and must keep loading files a future build wrote, while the backend names what a
/// driver is asked for. The mapping is total because the record validates its own
/// ranges - a data width outside 5..=8 cannot be saved - and the fallback below only
/// keeps this function total; no record that was written reaches it.
fn config_of(saved: &shellune_core::SerialConfig) -> SerialConfig {
    let data_bits = match saved.data_bits() {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        _ => DataBits::Eight,
    };
    let parity = match saved.parity() {
        SerialParity::None => Parity::None,
        SerialParity::Even => Parity::Even,
        SerialParity::Odd => Parity::Odd,
        SerialParity::Mark => Parity::Mark,
        SerialParity::Space => Parity::Space,
    };
    let stop_bits = match saved.stop_bits() {
        SerialStopBits::One => StopBits::One,
        SerialStopBits::Two => StopBits::Two,
    };
    let flow = match saved.flow() {
        SerialFlow::None => FlowControl::None,
        SerialFlow::Software => FlowControl::Software,
        SerialFlow::Hardware => FlowControl::Hardware,
    };
    SerialConfig::new(saved.baud(), data_bits, parity, stop_bits, flow)
}

/// What the Return key sends (R21).
///
/// A serial device is not a terminal emulator: nothing on its side turns a line feed
/// into a carriage return, and different equipment expects different pairs. The choice
/// is therefore a send habit, and it is applied to the bytes the *user* sends - typed
/// text, a paste, a pressed Return - and never to what the device returns. Rewriting
/// received bytes would corrupt a binary protocol whose 0x0d is a header, and would
/// make the transcript disagree with the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NewlineFormat {
    /// Send exactly what was typed: no line break is rewritten.
    #[default]
    AsTyped,
    /// Every line break becomes a carriage return, which is what a terminal sends.
    CarriageReturn,
    /// Every line break becomes a line feed.
    LineFeed,
    /// Every line break becomes a carriage return and a line feed.
    CarriageReturnLineFeed,
}

impl NewlineFormat {
    /// Every choice, in the order the menu offers them.
    pub const ALL: [Self; 4] = [
        Self::AsTyped,
        Self::CarriageReturn,
        Self::LineFeed,
        Self::CarriageReturnLineFeed,
    ];

    /// The short label the control shows.
    #[must_use]
    pub fn label(self) -> &'static str {
        self.localized_label(Locale::English)
    }

    /// The localized short label for the status bar button and tooltip.
    #[must_use]
    pub fn localized_label(self, locale: Locale) -> &'static str {
        match self {
            Self::AsTyped => locale.strings().serial_newline_as_typed,
            Self::CarriageReturn => "CR",
            Self::LineFeed => "LF",
            Self::CarriageReturnLineFeed => "CRLF",
        }
    }

    /// The bytes this format sends for one line break.
    #[must_use]
    pub fn ending(self) -> &'static [u8] {
        match self {
            Self::AsTyped => b"",
            Self::CarriageReturn => b"\r",
            Self::LineFeed => b"\n",
            Self::CarriageReturnLineFeed => b"\r\n",
        }
    }

    /// What is handed to the device for the bytes the user produced.
    ///
    /// A pair CR LF is one line break and is rewritten once, not twice, so a paste of
    /// a Windows text file does not become two breaks per line on the wire.
    #[must_use]
    pub fn apply(self, bytes: &[u8]) -> Vec<u8> {
        if self == Self::AsTyped {
            return bytes.to_vec();
        }
        let ending = self.ending();
        let mut sent = Vec::with_capacity(bytes.len() + 8);
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\r' || byte == b'\n' {
                sent.extend_from_slice(ending);
                // The second half of a CR LF pair belongs to the break just written.
                if byte == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
            } else {
                sent.push(byte);
            }
            index += 1;
        }
        sent
    }

    /// What the local echo shows for one send.
    ///
    /// The echo is what a person reads, not what the device sees: whatever ending was
    /// chosen, a line break has to move the caret to the next row, and the grid does
    /// that for CR LF alone. The bytes on the wire are unchanged - this only decides
    /// how the echoed copy of them is drawn.
    #[must_use]
    pub fn echo(self, bytes: &[u8]) -> Vec<u8> {
        let mut shown = Vec::with_capacity(bytes.len() + 8);
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\r' || byte == b'\n' {
                shown.extend_from_slice(b"\r\n");
                if byte == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
            } else {
                shown.push(byte);
            }
            index += 1;
        }
        shown
    }
}

impl From<SerialNewline> for NewlineFormat {
    fn from(value: SerialNewline) -> Self {
        match value {
            SerialNewline::AsTyped => Self::AsTyped,
            SerialNewline::Cr => Self::CarriageReturn,
            SerialNewline::Lf => Self::LineFeed,
            SerialNewline::Crlf => Self::CarriageReturnLineFeed,
        }
    }
}

impl From<NewlineFormat> for SerialNewline {
    fn from(value: NewlineFormat) -> Self {
        match value {
            NewlineFormat::AsTyped => Self::AsTyped,
            NewlineFormat::CarriageReturn => Self::Cr,
            NewlineFormat::LineFeed => Self::Lf,
            NewlineFormat::CarriageReturnLineFeed => Self::Crlf,
        }
    }
}
/// One open device, as a terminal pane drives it (R17, R21).
///
/// The reader and writer threads belong to the session inside; the pane sees only
/// this. Three things are kept beside it, and each is a fact a person needs:
///
/// * a send the queue refused - a bound is not a lost connection, so it is stated and
///   the session stays live;
/// * a frame the driver took in pieces - its remainder is not replayed, which the
///   backend reports and this passes on rather than hiding;
/// * a receive loss the driver reported - bytes that were on the wire and never
///   arrived, which no call can fail for.
pub struct SerialLink {
    session: SerialSession,
    /// Why the last send could not be queued, kept until a send succeeds.
    send_problem: Option<String>,
    /// The frame the driver did not finish, kept until the pane shows it.
    incomplete: Option<String>,
    /// The receive loss the driver reported, kept until the pane shows it.
    loss: Option<String>,
    /// Why a queued RS-232 break failed on the writer thread, kept until the pane shows it.
    break_problem: Option<String>,
}

impl SerialLink {
    /// Opens the device and formats any error in `locale`.
    ///
    /// # Errors
    ///
    /// Returns a localized description if the device could not be opened.
    pub fn open_for(target: &SerialTarget, locale: Locale) -> Result<Self, String> {
        SerialSession::open(target.device(), target.config())
            .map(Self::holding)
            .map_err(|error| describe_for(&error, locale))
    }

    /// Wraps an already open session.
    ///
    /// This is how the tests drive every rule a pane has with a real session behind
    /// it - reader, writer, bounded queue, close - over an in-memory port. Nothing in
    /// the application opens a port this way: a real device always goes through
    /// [`SerialLink::open`], which is the only call that reaches the system API.
    pub fn holding(session: SerialSession) -> Self {
        Self {
            session,
            send_problem: None,
            incomplete: None,
            loss: None,
            break_problem: None,
        }
    }

    /// The flow-control mode this open session was configured with.
    #[must_use]
    pub fn flow(&self) -> FlowControl {
        self.session.config().flow()
    }

    /// Sends a serial BREAK signal on the open line.
    ///
    /// # Errors
    ///
    /// Returns a localized error description if the port is closed or the driver refuses.
    pub fn send_break(&self, locale: Locale) -> Result<(), String> {
        self.session
            .send_break()
            .map_err(|error| describe_for(&error, locale))
    }

    /// Asserts or deasserts the DTR (Data Terminal Ready) control line.
    ///
    /// # Errors
    ///
    /// Returns a localized description when the backend/driver does not support DTR
    /// control or the call fails; the open session is not closed on refusal.
    pub fn set_dtr(&self, level: bool, locale: Locale) -> Result<(), String> {
        self.session
            .set_dtr(level)
            .map_err(|error| describe_signal_error("DTR", &error, locale))
    }

    /// Asserts or deasserts the RTS (Request To Send) control line.
    ///
    /// # Errors
    ///
    /// Returns a localized notice when RTS/CTS hardware flow control owns RTS, when the
    /// backend/driver does not support RTS control, or when the call fails; the open
    /// session is not closed on refusal.
    pub fn set_rts(&self, level: bool, locale: Locale) -> Result<(), String> {
        if self.session.config().flow() == FlowControl::Hardware {
            return Err(locale.strings().serial_rts_hw_flow_conflict.to_owned());
        }
        self.session
            .set_rts(level)
            .map_err(|error| describe_signal_error("RTS", &error, locale))
    }

    /// Reads the current modem input status lines (CTS, DSR, DCD, RI).
    ///
    /// # Errors
    ///
    /// Returns a localized description when the backend/driver does not expose modem
    /// status lines or the read fails; the open session is not closed on refusal.
    pub fn modem_status(&self, locale: Locale) -> Result<ModemStatus, String> {
        self.session.modem_status().map_err(|error| {
            if error.is(SerialCause::UnsupportedConfig) {
                locale.strings().serial_modem_status_unavailable.to_owned()
            } else {
                describe_for(&error, locale)
            }
        })
    }

    /// Queues bytes for the device, formatting any error in `locale`.
    ///
    /// Returns `Ok(true)` when queued, `Ok(false)` when refused.
    ///
    /// # Errors
    ///
    /// Returns a localized error if the session is no longer open.
    pub fn write_for(&mut self, bytes: &[u8], locale: Locale) -> Result<bool, String> {
        match self.session.send(bytes) {
            Ok(_) => {
                self.send_problem = None;
                Ok(true)
            }
            // A refusal is a pause, not an end: the queue is full and the same bytes
            // can be typed again. Ending the session here would kill a device that is
            // merely slower than the typist.
            Err(error) if error.is(SerialCause::QueueFull) => {
                self.send_problem = Some(describe_for(&error, locale));
                Ok(false)
            }
            Err(error) => Err(describe_for(&error, locale)),
        }
    }

    /// Polls the session and formats runtime warnings in `locale`.
    pub fn poll_for(&mut self, locale: Locale) -> Vec<SerialEvent> {
        let strings = locale.strings();
        let events = self.session.poll();
        for event in &events {
            match event {
                SerialEvent::SendIncomplete {
                    sent, requested, ..
                } => {
                    self.incomplete = Some(copy::fill(
                        strings.serial_send_incomplete,
                        &[
                            ("sent", &sent.to_string()),
                            ("requested", &requested.to_string()),
                        ],
                    ));
                }
                SerialEvent::ReceiveOverflow { notice } => {
                    self.loss = Some(match notice.lost {
                        Some(lost) => copy::fill(
                            strings.serial_receive_overflow_count,
                            &[("lost", &lost.to_string()), ("text", &notice.text)],
                        ),
                        None => {
                            copy::fill(strings.serial_receive_overflow, &[("text", &notice.text)])
                        }
                    });
                }
                SerialEvent::BreakFailed { error } => {
                    self.break_problem = Some(copy::fill(
                        strings.serial_break_failed,
                        &[("reason", &describe_for(error, locale))],
                    ));
                }
                SerialEvent::Received(_)
                | SerialEvent::Sent { .. }
                | SerialEvent::Disconnected { .. }
                | SerialEvent::Closed => {}
            }
        }
        events
    }

    /// Takes the reason the last send could not be queued, if there is one.
    pub fn take_send_problem(&mut self) -> Option<String> {
        self.send_problem.take()
    }

    /// Takes the unfinished frame the driver reported, if it reported one.
    pub fn take_incomplete(&mut self) -> Option<String> {
        self.incomplete.take()
    }

    /// Takes the receive loss the driver reported, if it reported one.
    pub fn take_loss(&mut self) -> Option<String> {
        self.loss.take()
    }

    /// Takes the asynchronous break failure reported by the writer thread, if any.
    pub fn take_break_problem(&mut self) -> Option<String> {
        self.break_problem.take()
    }

    /// Stops the session and releases the port, reporting what could not be sent in `locale`.
    ///
    /// The order is the backend one: in-flight I/O is cancelled, both threads are
    /// joined, and only then is the handle dropped. A close the driver never answers
    /// keeps the port in Closing and says so instead of reporting a release that did
    /// not happen, and the pane states that as the reason it is not finished.
    pub fn close_for(&mut self, locale: Locale) -> CloseReport {
        let strings = locale.strings();
        match self.session.close() {
            CloseOutcome::Closed {
                discarded_frames,
                discarded_bytes,
            } => CloseReport {
                released: true,
                note: (discarded_frames > 0).then(|| {
                    copy::fill(
                        strings.serial_close_discarded,
                        &[
                            ("frames", &discarded_frames.to_string()),
                            ("bytes", &discarded_bytes.to_string()),
                        ],
                    )
                }),
            },
            CloseOutcome::AlreadyClosed => CloseReport {
                released: true,
                note: None,
            },
            CloseOutcome::StillClosing { waited } => CloseReport {
                released: false,
                note: Some(copy::fill(
                    strings.serial_close_still_held,
                    &[("ms", &waited.as_millis().to_string())],
                )),
            },
        }
    }
}

/// What closing a serial session achieved (R17).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloseReport {
    /// Whether the port was really released.
    pub released: bool,
    /// What a person has to know about what remained, when anything did.
    pub note: Option<String>,
}
/// The reason a device could not be opened or kept open, phrased for a person in `locale`.
///
/// The cause the platform allowed comes first, the causes it could not separate
/// follow, then the system own detail, and the next step that cause points at closes
/// the sentence - because "port is in use" without "close the other program" leaves
/// the reader where they were. Every cause the backend names has a next step, so this
/// never returns a diagnostic without one.
#[must_use]
pub fn describe_for(error: &SerialError, locale: Locale) -> String {
    let mut text = String::new();
    if let Some(port) = error.port() {
        text.push_str(port);
        text.push_str(": ");
    }
    text.push_str(error.cause().label());
    let also: Vec<&'static str> = error
        .causes()
        .iter()
        .filter(|cause| **cause != error.cause())
        .map(|cause| cause.label())
        .collect();
    if !also.is_empty() {
        text.push_str(&format!(" ({}: ", locale.strings().serial_or));
        text.push_str(&also.join(", "));
        text.push(')');
    }
    if let Some(detail) = error.detail() {
        text.push_str(" - ");
        text.push_str(detail);
    }
    text.push_str(". ");
    text.push_str(error.cause().next_step());
    if let Some(raw) = error.raw() {
        text.push_str(&format!(" [{} {}]", raw.kind().label(), raw.code()));
    }
    text
}

/// Describes a DTR/RTS control failure in `locale`.
fn describe_signal_error(signal: &str, error: &SerialError, locale: Locale) -> String {
    let strings = locale.strings();
    if error.is(SerialCause::UnsupportedConfig) {
        return copy::fill(strings.serial_signal_unsupported, &[("signal", signal)]);
    }
    copy::fill(
        strings.serial_signal_failed,
        &[("signal", signal), ("reason", &describe_for(error, locale))],
    )
}

/// What a port list showed the last time it was asked (R21).
///
/// R21 asks that a list which could not be read and a machine with no ports be told
/// apart: they need different sentences and different next steps, and drawing both as
/// "no ports" would send a user to plug in a cable when the device service is down.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PortScan {
    /// The list has not been asked for yet.
    #[default]
    NotAsked,
    /// The system answered. An empty list is a real answer and is not an error.
    Ready(Vec<PortInfo>),
    /// The list could not be read, with the reason and its next step.
    Failed(String),
}

impl PortScan {
    /// Asks the system which ports exist right now, formatting any failure in `locale`.
    #[must_use]
    pub fn scan_for(locale: Locale) -> Self {
        match list_ports() {
            Ok(ports) => Self::Ready(ports),
            Err(error) => Self::Failed(describe_for(&error, locale)),
        }
    }

    /// The ports the system reported, newest answer only.
    #[must_use]
    pub fn ports(&self) -> &[PortInfo] {
        match self {
            Self::Ready(ports) => ports,
            Self::NotAsked | Self::Failed(_) => &[],
        }
    }

    /// Whether the system answered with no ports at all.
    ///
    /// Kept apart from "not asked" and from "could not be asked": only an answer that
    /// really listed nothing may say this machine has no ports.
    #[must_use]
    pub fn is_empty_machine(&self) -> bool {
        matches!(self, Self::Ready(ports) if ports.is_empty())
    }

    /// Whether a saved device is in the list, by the exact-name rule below.
    #[must_use]
    pub fn holds(&self, device: &str) -> bool {
        self.ports().iter().any(|port| same_device(port, device))
    }

    /// The ports as the labels a chooser shows.
    #[must_use]
    pub fn labels(&self) -> Vec<String> {
        self.ports()
            .iter()
            .map(|port| match port.description() {
                Some(description) => format!("{} - {description}", port.name()),
                None => port.name().to_owned(),
            })
            .collect()
    }
}

/// Whether a listed port is the device a saved record names.
///
/// The comparison is exact: the same name, or the same path, ignoring only the case
/// Windows writes a device map key in. It is deliberately not a prefix or similarity
/// match - a saved `COM3` is not satisfied by a `COM30` that happens to be plugged in,
/// because opening a different device than the one the user saved would be a session
/// that looks right and talks to the wrong thing. A reconnect to a device that is gone
/// therefore fails with the missing-port reason instead of silently moving.
#[must_use]
pub fn same_device(port: &PortInfo, device: &str) -> bool {
    let matches = |candidate: &str| candidate == device || candidate.eq_ignore_ascii_case(device);
    matches(port.name()) || matches(port.path())
}

/// What a saved device did when the list was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceChoice {
    /// The saved device is attached exactly as it was saved.
    Attached,
    /// It is not attached. Nothing is substituted for it.
    Missing,
}

impl DeviceChoice {
    /// Decides from a scan and the device a record names.
    #[must_use]
    pub fn of(scan: &PortScan, device: &str) -> Self {
        if scan.holds(device) {
            Self::Attached
        } else {
            Self::Missing
        }
    }
}
/// What one serial pane remembers and draws (R21).
///
/// The session itself is in [`SerialLink`] and exists only while the port is open.
/// This outlives it: the device the pane is about, the settings it was opened with,
/// the two send habits, the port list and the one line under the grid. That split is
/// what lets a pane whose port could not be opened still say which device, why, what
/// else is attached and what to do next - the case R21 asks not to draw as a terminal.
pub struct SerialPane {
    device: String,
    settings: String,
    format: NewlineFormat,
    echo: bool,
    hardware_flow: bool,
    dtr: bool,
    rts: bool,
    modem_status: Option<ModemStatus>,
    modem_status_supported: bool,
    modem_polled_at: Option<std::time::Instant>,
    ports: PortScan,
    note: Option<String>,
    note_tone: Tone,
    baud_picker_open: bool,
    pending_baud: Option<u32>,
}

impl SerialPane {
    /// The state of a pane for a saved device with an initial newline format.
    #[must_use]
    pub fn with_format(
        device: &str,
        settings: impl Into<String>,
        local_echo: bool,
        format: NewlineFormat,
    ) -> Self {
        Self {
            device: device.to_owned(),
            settings: settings.into(),
            format,
            echo: local_echo,
            hardware_flow: false,
            dtr: true,
            rts: true,
            modem_status: None,
            modem_status_supported: true,
            modem_polled_at: None,
            ports: PortScan::NotAsked,
            note: None,
            note_tone: Tone::Warning,
            baud_picker_open: false,
            pending_baud: None,
        }
    }

    /// Updates the device path shown in the status bar after switching ports.
    pub fn set_device(&mut self, device: impl Into<String>) {
        self.device = device.into();
    }

    /// Updates the formatted line settings shown in the status bar after switching baud (R11).
    pub fn set_settings(&mut self, settings: impl Into<String>) {
        self.settings = settings.into();
        self.baud_picker_open = false;
        self.pending_baud = None;
    }

    /// Parses the leading baud rate from the current settings summary, if present.
    #[must_use]
    pub fn current_baud(&self) -> Option<u32> {
        self.settings
            .split_whitespace()
            .next()
            .and_then(|token| token.parse::<u32>().ok())
    }

    /// Whether the inline baud rate picker is open.
    #[must_use]
    pub fn baud_picker_open(&self) -> bool {
        self.baud_picker_open
    }

    /// Toggles the inline baud rate picker.
    pub fn toggle_baud_picker(&mut self) {
        self.baud_picker_open = !self.baud_picker_open;
        if !self.baud_picker_open {
            self.pending_baud = None;
        }
    }

    /// The baud rate awaiting user confirmation before releasing and reopening the port.
    #[must_use]
    pub fn pending_baud(&self) -> Option<u32> {
        self.pending_baud
    }

    /// Sets or clears the baud rate awaiting confirmation.
    pub fn set_pending_baud(&mut self, baud: Option<u32>) {
        self.pending_baud = baud;
    }

    /// The device the pane is about.
    #[must_use]
    pub fn device(&self) -> &str {
        &self.device
    }

    /// The settings the port was opened with.
    #[must_use]
    pub fn settings(&self) -> &str {
        &self.settings
    }

    /// What the Return key sends.
    #[must_use]
    pub fn format(&self) -> NewlineFormat {
        self.format
    }

    /// Chooses what the Return key sends. It applies to the next send.
    pub fn set_format(&mut self, format: NewlineFormat) {
        self.format = format;
    }

    /// Whether typed text is echoed locally.
    #[must_use]
    pub fn echo(&self) -> bool {
        self.echo
    }

    /// Turns the local echo on or off.
    pub fn set_echo(&mut self, echo: bool) {
        self.echo = echo;
    }

    /// Whether the active serial configuration uses RTS/CTS hardware flow control.
    #[must_use]
    pub fn hardware_flow(&self) -> bool {
        self.hardware_flow
    }

    /// Records whether the active serial configuration uses RTS/CTS hardware flow control.
    pub fn set_hardware_flow(&mut self, hardware_flow: bool) {
        self.hardware_flow = hardware_flow;
    }

    /// Whether DTR is currently asserted on this pane.
    #[must_use]
    pub fn dtr(&self) -> bool {
        self.dtr
    }

    /// Updates the displayed DTR level.
    pub fn set_dtr(&mut self, dtr: bool) {
        self.dtr = dtr;
    }

    /// Whether RTS is currently asserted on this pane.
    #[must_use]
    pub fn rts(&self) -> bool {
        self.rts
    }

    /// Updates the displayed RTS level.
    pub fn set_rts(&mut self, rts: bool) {
        self.rts = rts;
    }

    /// Latest modem input status lines read from the active session, if available.
    #[must_use]
    pub fn modem_status(&self) -> Option<ModemStatus> {
        self.modem_status
    }

    /// Updates the cached modem input status lines.
    pub fn set_modem_status(&mut self, status: Option<ModemStatus>) {
        self.modem_status = status;
    }

    /// Whether periodic modem status polling is supported on the current port.
    #[must_use]
    pub fn modem_status_supported(&self) -> bool {
        self.modem_status_supported
    }

    /// Records whether the current port supports reading modem status lines.
    pub fn set_modem_status_supported(&mut self, supported: bool) {
        self.modem_status_supported = supported;
    }

    /// When the modem input lines were last polled, if ever.
    #[must_use]
    pub fn modem_polled_at(&self) -> Option<std::time::Instant> {
        self.modem_polled_at
    }

    /// Records the current instant as the last modem status poll time.
    pub fn note_modem_polled(&mut self) {
        self.modem_polled_at = Some(std::time::Instant::now());
    }

    /// Resets the modem poll timestamp so the next drain probes immediately.
    pub fn clear_modem_poll_timer(&mut self) {
        self.modem_polled_at = None;
    }

    /// The port list as it was last answered.
    #[must_use]
    pub fn ports(&self) -> &PortScan {
        &self.ports
    }

    /// Asks the system again, formatting any error in `locale`.
    ///
    /// It replaces the answer whether the list was read or not, so a service that came
    /// back is reflected without reopening the pane.
    pub fn refresh_ports_for(&mut self, locale: Locale) {
        self.ports = PortScan::scan_for(locale);
    }

    /// Puts a port list the pane was handed, without asking the system.
    ///
    /// The tests drive the two empty situations the system cannot be made to produce on
    /// demand with it, and so does the capture probe; the control above is what the
    /// application uses.
    #[cfg(any(test, feature = "ui-capture"))]
    pub fn show_ports(&mut self, ports: PortScan) {
        self.ports = ports;
    }

    /// The one line the pane says about its line, when it has one.
    #[must_use]
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Severity tone of the current status note.
    #[must_use]
    pub fn note_tone(&self) -> Tone {
        self.note_tone
    }

    /// Replaces the status note along with its severity tone.
    pub fn set_note_with_tone(&mut self, note: Option<String>, tone: Tone) {
        self.note = note;
        self.note_tone = tone;
    }

    /// Dismisses the current status note.
    pub fn clear_note(&mut self) {
        self.note = None;
    }

    /// Keeps the newest of two things worth saying about the line with an explicit tone.
    ///
    /// Only one line is drawn, so the newest fact replaces the older one: a refused
    /// send that was followed by a lost byte should not hide the loss behind it.
    pub fn say_with_tone(&mut self, note: impl Into<String>, tone: Tone) {
        self.note = Some(note.into());
        self.note_tone = tone;
    }
}
