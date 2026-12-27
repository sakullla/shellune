//! Remote desktop sessions: the surface an RDP or VNC session draws (R8, R10,
//! R17-R20, R23).
//!
//! Three layers, kept apart so that the parts with rules can be tested without a
//! server, a window or the native libraries:
//!
//! * [DesktopTarget] - what a saved connection asks for, translated from the
//!   record and nothing else. It carries no password: the secret goes from the
//!   store into [NativeLink] and is never copied into a value the surface keeps.
//! * [DesktopSurface], [InputQueue] and [content_rect] - the framebuffer, the
//!   ordered input queue and the pixel geometry. They are pure data: a frame is
//!   copied in the order the protocol sent it, input leaves in the order the user
//!   produced it, and a pointer is mapped through the same fit the window draws.
//! * [DesktopLink] - the one seam to a protocol implementation. The native
//!   backend is [NativeLink]; a test drives the same seam with a script instead
//!   of a socket, which is what lets the ordering and release rules be proven on a
//!   machine that has no RDP or VNC server.
//!
//! Nothing here pretends an endpoint was verified. [availability] reports what
//! this build can really do, and a session whose protocol is not built says so
//! instead of opening a pane that could never show a picture.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Bounds, ObjectFit, Pixels, px, size};
use shellune_core::{
    ConnectionRecord, ProtocolKind, RdpCertificatePolicy, SessionFailure, VncSecurity,
};
pub use shellune_desktop::{AudioState, ClipboardEntry, ClipboardKind, DriveProblem, Notice};

/// How often a live surface looks for frames and state changes.
///
/// A desktop coalesces its own dirty regions, so this is only the interval at
/// which a batch is taken off the link and applied; 12ms is below the point where
/// moving a window feels delayed and far above the rate a remote desktop produces
/// regions at.
pub const DESKTOP_POLL_INTERVAL: Duration = Duration::from_millis(12);

/// The largest desktop edge this surface allocates for.
///
/// A server that announces an absurd size is refused instead of asking for a
/// framebuffer that could not be drawn: 8192 pixels on both axes is an 8K display,
/// which is already more than any endpoint this build targets.
pub const MAX_DESKTOP_EDGE: u32 = 8192;

/// Why a desktop link could not be created or used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// This build has no native backend for the protocol.
    Unavailable(String),
    /// The handle exists but is not in a state that accepts this call.
    State,
    /// The argument was refused before anything was sent.
    Argument,
    /// The protocol worker did not stop in time; its resources stay alive.
    Timeout,
    /// The backend reported an internal failure.
    Internal,
    /// The loopback bridge to the connection's proxy could not be opened (R5).
    Bridge(String),
}

impl LinkError {
    /// The reason as the user's sentence.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::Unavailable(reason) => format!("this build has no desktop backend ({reason})"),
            Self::State => "the desktop session is not in a state that accepts input".to_owned(),
            Self::Argument => "the desktop session refused that request".to_owned(),
            Self::Timeout => "the desktop worker did not stop in time".to_owned(),
            Self::Internal => "the desktop backend reported an internal failure".to_owned(),
            Self::Bridge(reason) => reason.clone(),
        }
    }
}

/// Whether this build can open a protocol at all (R20, R23).
///
/// Read from the linked library itself, so a build without the native sources
/// reports the reason instead of offering a connection that would fail later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    /// The backend is linked; the string is its own version report.
    Built(String),
    /// Nothing is linked; the string is why.
    Missing(String),
}

impl Availability {
    /// Whether a session of this protocol can be attempted.
    #[must_use]
    pub fn is_built(&self) -> bool {
        matches!(self, Self::Built(_))
    }

    /// The text a surface shows about the backend.
    #[must_use]
    pub fn report(&self) -> &str {
        match self {
            Self::Built(info) | Self::Missing(info) => info,
        }
    }
}

/// What a stored RDP or VNC connection asks for.
///
/// Built from the record so that the pane never reads a host file: the surface
/// knows a name, an address and the two policies, and the password is handed to
/// the link separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopTarget {
    protocol: ProtocolKind,
    name: String,
    address: String,
    port: u16,
    user: Option<String>,
    domain: Option<String>,
    certificate: RdpCertificatePolicy,
    security: VncSecurity,
    /// Whether the clipboard is shared with the remote side (R6).
    clipboard: bool,
    /// Whether remote desktop audio playback is enabled (R8).
    audio: bool,
    /// The local folder offered to a RDP server as a drive, when one is chosen.
    drive_folder: Option<String>,
    /// The proxy the connection is carried through, via a loopback bridge (R5).
    proxy: Option<shellune_core::ProxyConfig>,
}

impl DesktopTarget {
    /// The target of a saved connection, or None for a protocol that has no
    /// desktop surface.
    #[must_use]
    pub fn of_record(record: &ConnectionRecord) -> Option<Self> {
        match record {
            ConnectionRecord::Rdp(config) => Some(Self {
                protocol: ProtocolKind::Rdp,
                name: config.name().to_owned(),
                address: config.address().to_owned(),
                port: config.port().get(),
                user: config.user().map(str::to_owned),
                domain: config.domain().map(str::to_owned),
                certificate: config.certificate(),
                security: VncSecurity::Automatic,
                clipboard: config.clipboard(),
                audio: config.audio(),
                drive_folder: config.drive_folder().map(str::to_owned),
                proxy: config.proxy().cloned(),
            }),
            ConnectionRecord::Vnc(config) => Some(Self {
                protocol: ProtocolKind::Vnc,
                name: config.name().to_owned(),
                address: config.address().to_owned(),
                port: config.port().get(),
                user: config.user().map(str::to_owned),
                domain: None,
                certificate: RdpCertificatePolicy::Ask,
                security: config.security(),
                clipboard: config.clipboard(),
                audio: config.audio(),
                // A VNC server has no drive channel to offer a folder on.
                drive_folder: None,
                proxy: config.proxy().cloned(),
            }),
            ConnectionRecord::Ssh(_)
            | ConnectionRecord::Serial(_)
            | ConnectionRecord::Telnet(_) => None,
        }
    }

    /// The protocol this target speaks.
    #[must_use]
    pub fn protocol(&self) -> ProtocolKind {
        self.protocol
    }

    /// The saved name, for the tab and the status card.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What a status line says it is dialling.
    #[must_use]
    pub fn target(&self) -> String {
        format!("{}:{}", self.address, self.port)
    }

    /// The address a link dials.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The port a link dials.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The account, when the record has one.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    pub fn set_user(&mut self, user: String) {
        self.user = Some(user);
    }

    /// The Windows domain, when the record has one.
    #[must_use]
    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    /// What the connection does with a server certificate it has not been told to
    /// trust. Only RDP presents one.
    #[must_use]
    pub fn certificate(&self) -> RdpCertificatePolicy {
        self.certificate
    }

    /// How much this connection insists on encryption, for VNC.
    #[must_use]
    pub fn security(&self) -> VncSecurity {
        self.security
    }

    /// Whether this connection shares the clipboard with the remote side (R6).
    #[must_use]
    pub fn clipboard(&self) -> bool {
        self.clipboard
    }

    /// Whether this connection enables remote desktop audio playback (R8).
    #[must_use]
    pub fn audio(&self) -> bool {
        self.audio
    }

    /// The local folder an RDP connection maps as a remote drive, if any (R5).
    #[must_use]
    pub fn drive_folder(&self) -> Option<&str> {
        self.drive_folder.as_deref()
    }

    /// The proxy this connection is carried through, when it has one (R5).
    #[must_use]
    pub fn proxy(&self) -> Option<&shellune_core::ProxyConfig> {
        self.proxy.as_ref()
    }

    /// Whether this connection asks for an encrypted transport.
    ///
    /// False for every RDP connection this build makes - the shim negotiates the
    /// standard RDP security - and false for a VNC connection set to the server's
    /// default, which may negotiate an unencrypted type. The surface reports
    /// exactly this and never labels such a session secure.
    #[must_use]
    pub fn requires_encryption(&self) -> bool {
        self.protocol == ProtocolKind::Vnc && self.security == VncSecurity::EncryptedOnly
    }
}

/// What the backend reported about one protocol.
#[must_use]
pub fn availability(protocol: ProtocolKind) -> Availability {
    let protocol = match protocol {
        ProtocolKind::Rdp => shellune_desktop::Protocol::Rdp,
        ProtocolKind::Vnc => shellune_desktop::Protocol::Vnc,
        // A local, SSH or serial session has no desktop backend to ask about.
        ProtocolKind::Ssh | ProtocolKind::Serial | ProtocolKind::Telnet => {
            return Availability::Missing("this protocol has no desktop backend".to_owned());
        }
    };
    match shellune_desktop::backend_info(protocol) {
        Ok(info) => Availability::Built(info),
        Err(error) => Availability::Missing(error.to_string()),
    }
}

/// One dirty region, already copied out of the protocol library's buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// Left edge in desktop pixels.
    pub x: i32,
    /// Top edge in desktop pixels.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
    /// The desktop the region belongs to.
    pub desktop_width: u32,
    /// The desktop the region belongs to.
    pub desktop_height: u32,
    /// Bytes per row in pixels, which may exceed width * 4.
    pub stride: u32,
    /// BGRA pixels, height rows of stride bytes.
    pub pixels: Vec<u8>,
}

/// What a link reports. The variants are delivered in protocol order and are
/// applied in the order they arrive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// The session's state changed.
    State {
        /// Where the session is now.
        state: LinkState,
        /// Why it left the previous state, when it failed.
        failure: LinkFailure,
        /// A protocol detail number, for diagnostics only.
        detail: i32,
        /// The shim's own text, for the disclosure.
        reason: String,
    },
    /// The framebuffer changed size and keeps the specified top-left pixels.
    FrameResize {
        size: (u32, u32),
        retained: (u32, u32),
    },
    /// A dirty region of the desktop.
    Frame(Region),
    /// The remote cursor can now be positioned locally.
    Pointer(shellune_desktop::PointerShape),
    /// The server asks whether its certificate is trusted.
    Certificate {
        /// Must be echoed with the answer.
        request_id: u32,
        /// The server that presented it.
        host: String,
        /// Certificate subject.
        subject: String,
        /// Certificate issuer.
        issuer: String,
        /// Fingerprint, shown before any decision.
        fingerprint: String,
        /// The shim's own flag word.
        flags: u32,
    },
    /// The peer copied something: every format of that one copy the backend could
    /// fetch, each kind at most once (R1-R3).
    Clipboard {
        /// The formats, text already decoded to UTF-8.
        entries: Vec<ClipboardEntry>,
    },
    /// Something the user should know that does not change the session's state: a
    /// clipboard the server refused, text that was cut, a folder that was not mapped.
    Notice(Notice),
    /// Remote desktop audio playback status changed (R8).
    AudioState(AudioState),
}

/// Where a desktop session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// Created, not dialled.
    Idle,
    /// Dialling, handshaking or authenticating.
    Connecting,
    /// Live: frames and input flow.
    Connected,
    /// Closing, either on request or because the peer went away.
    Closing,
    /// Stopped.
    Closed,
    /// Could not start, or stopped with this reason.
    Failed(LinkFailure),
}

/// Why a desktop session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailure {
    /// Nothing failed.
    None,
    /// The address could not be reached.
    Connect,
    /// TLS negotiation failed.
    Tls,
    /// The credentials were refused.
    Authentication,
    CredentialsRequired,
    /// The certificate was not accepted.
    CertificateRejected,
    /// The server offered only a security type this build cannot negotiate.
    UnsupportedSecurity,
    /// The protocol layer reported an error.
    Protocol,
    /// The transport reported an error.
    Io,
    /// The attempt was cancelled.
    Cancelled,
    /// The peer closed the session.
    RemoteClosed,
    /// A limit was hit.
    Limit,
    /// The shim reported an internal failure.
    Internal,
    /// A failure number this build does not know.
    Unknown(i32),
}

impl LinkFailure {
    /// The failure as the session record states it (R17).
    ///
    /// One projection, so a tab, a status card and a log line cannot disagree
    /// about why a session ended. The reason is the layer's own text and never
    /// carries a credential.
    #[must_use]
    pub fn session_failure(
        &self,
        reason: &str,
        protocol: ProtocolKind,
        target: &str,
        was_live: bool,
    ) -> SessionFailure {
        let detail = |fallback: &str| {
            if reason.trim().is_empty() {
                fallback.to_owned()
            } else {
                reason.to_owned()
            }
        };
        match self {
            Self::Authentication | Self::CredentialsRequired => {
                SessionFailure::AuthenticationFailed
            }
            Self::CertificateRejected => SessionFailure::HostKeyRejected,
            Self::UnsupportedSecurity => SessionFailure::ConnectionFailed {
                reason: format!(
                    "the server offers only a security type this build cannot negotiate ({})",
                    detail("no detail")
                ),
            },
            Self::Tls => SessionFailure::ConnectionFailed {
                reason: format!("the encrypted transport failed: {}", detail("no detail")),
            },
            Self::Connect => SessionFailure::ConnectionFailed {
                reason: detail("the address could not be reached"),
            },
            Self::Cancelled => SessionFailure::ConnectionFailed {
                reason: "the connection attempt was cancelled".to_owned(),
            },
            Self::Limit => SessionFailure::DesktopIoFailed {
                protocol,
                host: target.to_owned(),
                reason: detail("the session reached a limit of this build"),
            },
            Self::RemoteClosed => SessionFailure::ConnectionLost,
            Self::Protocol | Self::Io | Self::Internal | Self::Unknown(_) => {
                if was_live {
                    SessionFailure::DesktopIoFailed {
                        protocol,
                        host: target.to_owned(),
                        reason: detail("the desktop session stopped"),
                    }
                } else {
                    SessionFailure::ConnectionFailed {
                        reason: detail("the desktop session could not start"),
                    }
                }
            }
            Self::None => SessionFailure::ConnectionLost,
        }
    }
}

/// The framebuffer one desktop session draws into.
///
/// The canvas is allocated once per negotiated size and every region is copied
/// into it in the order it arrived. A region that does not fit is refused rather
/// than written past the end: a wrong stride would otherwise be an out-of-bounds
/// write in this process.
#[derive(Default)]
pub struct DesktopSurface {
    width: u32,
    height: u32,
    tiles: Vec<Option<Arc<[u8]>>>,
    dirty_tiles: Vec<bool>,
    applied: u64,
}

/// Maximum upload for a small update confined to a single tile: 256 KiB.
pub const DESKTOP_TILE: u32 = 256;

impl DesktopSurface {
    /// A surface with no picture yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The negotiated desktop size, or (0, 0) before the first frame.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether anything has been drawn.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.tiles.is_empty()
    }

    /// Pack a snapshot of the framebuffer (BGRA) for screenshots and pixel assertions.
    /// Painting uses the tiles directly.
    #[must_use]
    pub fn pixels(&self) -> Vec<u8> {
        let mut snapshot = vec![0; self.width as usize * self.height as usize * 4];
        for (i, tile) in self.tiles.iter().enumerate() {
            let Some(tile) = tile else { continue };
            let (x, y, w, _) = self.tile_rect(i);
            for (line, row) in tile.chunks_exact(w as usize * 4).enumerate() {
                let at = ((y as usize + line) * self.width as usize + x as usize) * 4;
                snapshot[at..at + row.len()].copy_from_slice(row);
            }
        }
        snapshot
    }

    /// How many regions have been applied, which is what proves none was dropped.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn applied(&self) -> u64 {
        self.applied
    }

    /// Drops the picture, for a session that is starting again.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.tiles.clear();
        self.dirty_tiles.clear();
        self.applied = 0;
    }

    /// Moves intact tiles and copies only retained pixels from boundary tiles.
    pub fn resize(&mut self, (width, height): (u32, u32), retained: (u32, u32)) {
        if self.is_empty() || !Self::valid_size(width, height) {
            return;
        }
        let old_width = self.width;
        let old_height = self.height;
        let keep_width = retained.0.min(old_width).min(width);
        let keep_height = retained.1.min(old_height).min(height);
        let old_columns = old_width.div_ceil(DESKTOP_TILE);
        let columns = width.div_ceil(DESKTOP_TILE);
        let count = (columns * height.div_ceil(DESKTOP_TILE)) as usize;
        let mut old_tiles = std::mem::replace(&mut self.tiles, vec![None; count]);
        let old_dirty = std::mem::replace(&mut self.dirty_tiles, vec![true; count]);
        self.width = width;
        self.height = height;

        for ty in 0..keep_height.div_ceil(DESKTOP_TILE) {
            for tx in 0..keep_width.div_ceil(DESKTOP_TILE) {
                let old_index = (ty * old_columns + tx) as usize;
                let Some(old_tile) = old_tiles[old_index].take() else {
                    continue;
                };
                let index = (ty * columns + tx) as usize;
                let (x, y, w, h) = self.tile_rect(index);
                let old_w = DESKTOP_TILE.min(old_width - x);
                let old_h = DESKTOP_TILE.min(old_height - y);
                let keep_w = w.min(keep_width - x);
                let keep_h = h.min(keep_height - y);
                if (keep_w, keep_h) == (w, h) && (old_w, old_h) == (w, h) {
                    self.tiles[index] = Some(old_tile);
                    self.dirty_tiles[index] = old_dirty[old_index];
                } else {
                    let mut tile = vec![0; (w * h * 4) as usize];
                    let row = (keep_w * 4) as usize;
                    for line in 0..keep_h as usize {
                        let from = line * (old_w * 4) as usize;
                        let to = line * (w * 4) as usize;
                        tile[to..to + row].copy_from_slice(&old_tile[from..from + row]);
                    }
                    self.tiles[index] = Some(tile.into());
                }
            }
        }
    }

    fn valid_size(width: u32, height: u32) -> bool {
        width > 0
            && height > 0
            && width <= MAX_DESKTOP_EDGE
            && height <= MAX_DESKTOP_EDGE
            && u64::from(width) * u64::from(height) * 4 <= shellune_desktop::MAX_FRAME_BYTES as u64
    }

    /// Copies one region in. Returns whether the canvas accepted it.
    ///
    /// The size is checked first: a region that belongs to another desktop
    /// reallocates the canvas and its own pixels are then copied into it, which is
    /// what makes a resolution change after a resize show the new frame instead of
    /// stretching the old one.
    pub fn apply(&mut self, region: &Region) -> bool {
        let (width, height) = (region.desktop_width, region.desktop_height);
        if !Self::valid_size(width, height) || region.width <= 0 || region.height <= 0 {
            return false;
        }
        let right = region.x.saturating_add(region.width);
        let bottom = region.y.saturating_add(region.height);
        if region.x < 0 || region.y < 0 || right > width as i32 || bottom > height as i32 {
            return false;
        }
        let row = region.width as usize * 4;
        let stride = region.stride as usize;
        if stride < row {
            return false;
        }
        let needed = (region.height as usize - 1)
            .saturating_mul(stride)
            .saturating_add(row);
        if region.pixels.len() < needed {
            return false;
        }
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            let count = (width.div_ceil(DESKTOP_TILE) * height.div_ceil(DESKTOP_TILE)) as usize;
            self.tiles = vec![None; count];
            self.dirty_tiles = vec![true; count];
        }
        let columns = width.div_ceil(DESKTOP_TILE);
        let (left, top, right, bottom) = (
            region.x as u32,
            region.y as u32,
            right as u32,
            bottom as u32,
        );
        for ty in top / DESKTOP_TILE..=(bottom - 1) / DESKTOP_TILE {
            for tx in left / DESKTOP_TILE..=(right - 1) / DESKTOP_TILE {
                let i = (ty * columns + tx) as usize;
                let (x, y, w, h) = self.tile_rect(i);
                let x0 = left.max(x);
                let length = (right.min(x + w) - x0) as usize * 4;
                let tile =
                    self.tiles[i].get_or_insert_with(|| vec![0; (w * h * 4) as usize].into());
                for line in top.max(y)..bottom.min(y + h) {
                    let src = (line - top) as usize * stride + (x0 - left) as usize * 4;
                    let dst = ((line - y) * w + x0 - x) as usize * 4;
                    let input = &region.pixels[src..src + length];
                    // The wire's fourth byte is often padding. Compare the
                    // opaque pixels that would actually be uploaded.
                    if tile[dst..dst + length]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(input.as_chunks::<4>().0)
                        .all(|(old, new)| *old == [new[0], new[1], new[2], 255])
                    {
                        continue;
                    }
                    let target = &mut Arc::make_mut(tile)[dst..dst + length];
                    for (pixel, source) in target
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(input.as_chunks::<4>().0)
                    {
                        *pixel = [source[0], source[1], source[2], 255];
                    }
                    self.dirty_tiles[i] = true;
                }
            }
        }
        self.applied += 1;
        true
    }

    pub fn has_dirty_tiles(&self) -> bool {
        self.dirty_tiles.iter().any(|d| *d)
    }

    pub fn take_dirty_tiles(&mut self) -> impl Iterator<Item = usize> + '_ {
        self.dirty_tiles
            .iter_mut()
            .enumerate()
            .filter_map(|(i, dirty)| std::mem::take(dirty).then_some(i))
    }

    fn tile_rect(&self, index: usize) -> (u32, u32, u32, u32) {
        let columns = self.width.div_ceil(DESKTOP_TILE);
        let x = index as u32 % columns * DESKTOP_TILE;
        let y = index as u32 / columns * DESKTOP_TILE;
        (
            x,
            y,
            DESKTOP_TILE.min(self.width - x),
            DESKTOP_TILE.min(self.height - y),
        )
    }

    pub fn tile(&self, index: usize) -> Option<(u32, u32, Arc<[u8]>)> {
        let (_, _, w, h) = self.tile_rect(index);
        self.tiles[index].clone().map(|p| (w, h, p))
    }
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }
}

/// One key the surface sent, in both forms a protocol may need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyCodes {
    /// PC set 1 scan code, which RDP carries.
    pub scancode: u32,
    /// X11 keysym, which VNC carries.
    pub keysym: u32,
    /// Whether the code needs the extended prefix.
    pub extended: bool,
    /// Whether producing this character needs Shift held on a US layout.
    pub shift: bool,
}

/// The mouse buttons, as one mask both protocols understand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons(u8);

impl Buttons {
    /// Left button.
    pub const LEFT: Buttons = Buttons(1);
    /// Middle button.
    pub const MIDDLE: Buttons = Buttons(2);
    /// Right button.
    pub const RIGHT: Buttons = Buttons(4);
    /// One wheel step up.
    pub const WHEEL_UP: Buttons = Buttons(8);
    /// One wheel step down.
    pub const WHEEL_DOWN: Buttons = Buttons(16);
    /// One wheel step left.
    pub const WHEEL_LEFT: Buttons = Buttons(32);
    /// One wheel step right.
    pub const WHEEL_RIGHT: Buttons = Buttons(64);

    /// No button at all.
    #[must_use]
    pub fn none() -> Self {
        Self(0)
    }

    /// This mask with another button added.
    #[must_use]
    pub fn with(self, other: Buttons) -> Buttons {
        Buttons(self.0 | other.0)
    }

    /// This mask without another button.
    #[must_use]
    pub fn without(self, other: Buttons) -> Buttons {
        Buttons(self.0 & !other.0)
    }

    /// Whether the mask holds a button.
    #[must_use]
    pub fn contains(self, other: Buttons) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the mask holds any of the three pointer buttons.
    #[must_use]
    pub fn any_button(self) -> bool {
        self.0 & (Self::LEFT.0 | Self::MIDDLE.0 | Self::RIGHT.0) != 0
    }
}

/// One thing the user asked the remote desktop to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopInput {
    /// A key went down or up.
    Key {
        /// The code in both forms.
        codes: KeyCodes,
        /// Whether it is a press.
        down: bool,
    },
    /// Unicode text committed by an input method or non-US keyboard layout.
    UnicodeText(String),
    /// The pointer moved, or a button changed.
    Pointer {
        /// Position on the remote desktop.
        x: u16,
        /// Position on the remote desktop.
        y: u16,
        /// The buttons held after this event.
        buttons: Buttons,
    },
    /// What this computer's clipboard holds, offered to the remote clipboard.
    Clipboard(Vec<ClipboardEntry>),
}

/// The remote desktop's input queue.
///
/// Everything the user does is queued and then sent in the order it happened: a
/// press cannot overtake the release before it, and a pointer move that arrives
/// between two button changes keeps its place. Releasing everything at once - on a
/// lost focus, a hidden window or a close - appends the releases to the same queue
/// instead of sending them out of order, so the remote side never sees a key held
/// after the session that held it is gone.
#[derive(Default)]
pub struct InputQueue {
    queued: VecDeque<DesktopInput>,
    keys: Vec<KeyCodes>,
    buttons: Buttons,
    /// Where the pointer was last put, kept across flushes so a release queued
    /// after the queue was sent goes to the same pixel instead of the corner.
    position: (u16, u16),
    motion_tail: bool,
}

impl InputQueue {
    /// An empty queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The keys this queue believes are held down.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn held_keys(&self) -> &[KeyCodes] {
        &self.keys
    }

    /// The buttons this queue believes are held.
    #[must_use]
    pub fn held_buttons(&self) -> Buttons {
        self.buttons
    }

    /// Queues a key press or release.
    ///
    /// A shifted character on a US layout is sent as the base key with Shift held
    /// around it, which is what the remote side needs to produce the character the
    /// user typed; the pair keeps its order in the queue.
    pub fn push_key(&mut self, codes: KeyCodes, down: bool) {
        self.motion_tail = false;
        if down {
            let needs_shift = codes.shift && !self.shift_held();
            if needs_shift {
                self.queued.push_back(DesktopInput::Key {
                    codes: SHIFT_LEFT,
                    down: true,
                });
                self.keys.push(SHIFT_LEFT);
            }
            self.queued
                .push_back(DesktopInput::Key { codes, down: true });
            if !self.keys.contains(&codes) {
                self.keys.push(codes);
            }
            return;
        }
        self.queued
            .push_back(DesktopInput::Key { codes, down: false });
        if let Some(index) = self.keys.iter().rposition(|held| *held == codes) {
            self.keys.remove(index);
            // A Shift this queue pressed for a shifted character goes up with it.
            if codes.shift && self.keys.contains(&SHIFT_LEFT) {
                self.keys.retain(|held| *held != SHIFT_LEFT);
                self.queued.push_back(DesktopInput::Key {
                    codes: SHIFT_LEFT,
                    down: false,
                });
            }
        }
    }

    /// Holds or lets go of one modifier, so the remote side holds what the user
    /// holds here. Returns whether anything was queued: a modifier already in the
    /// wanted state adds nothing.
    ///
    /// A shortcut is a modifier held around a key, and the window reports the
    /// modifiers with the key rather than as keys of their own; this is how Ctrl+V
    /// reaches the remote side as Ctrl+V instead of a bare V (R4).
    pub fn set_modifier(&mut self, codes: KeyCodes, down: bool) -> bool {
        let held = self
            .keys
            .iter()
            .any(|key| key.scancode == codes.scancode && key.extended == codes.extended);
        if held == down {
            return false;
        }
        if down {
            self.push_key(codes, true);
        } else {
            self.motion_tail = false;
            self.queued
                .push_back(DesktopInput::Key { codes, down: false });
            self.keys
                .retain(|key| !(key.scancode == codes.scancode && key.extended == codes.extended));
        }
        true
    }

    fn shift_held(&self) -> bool {
        self.keys
            .iter()
            .any(|held| held.scancode == SHIFT_LEFT.scancode)
    }

    /// Queues a pointer state.
    pub fn push_pointer(&mut self, x: u16, y: u16, buttons: Buttons) {
        let motion = buttons == self.buttons;
        if motion
            && self.motion_tail
            && let Some(DesktopInput::Pointer {
                x: old_x, y: old_y, ..
            }) = self.queued.back_mut()
        {
            *old_x = x;
            *old_y = y;
            self.position = (x, y);
            return;
        }
        self.motion_tail = motion;
        self.buttons = buttons;
        self.position = (x, y);
        self.queued
            .push_back(DesktopInput::Pointer { x, y, buttons });
    }

    /// Queues one wheel step at a position, keeping the buttons that are held.
    pub fn push_wheel(&mut self, x: u16, y: u16, step: Buttons) {
        self.position = (x, y);
        self.motion_tail = false;
        self.queued.push_back(DesktopInput::Pointer {
            x,
            y,
            buttons: self.buttons.with(step),
        });
        self.queued.push_back(DesktopInput::Pointer {
            x,
            y,
            buttons: self.buttons,
        });
    }

    /// Queues what this computer's clipboard holds for the remote clipboard.
    ///
    /// It keeps its place among the keys: a paste shortcut queued after it reaches
    /// the remote side after the content it pastes.
    pub fn push_clipboard(&mut self, entries: Vec<ClipboardEntry>) {
        self.motion_tail = false;
        self.queued.push_back(DesktopInput::Clipboard(entries));
    }

    /// Queues Unicode text committed via IME or a non-US keyboard layout.
    pub fn push_unicode_text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.motion_tail = false;
        self.queued.push_back(DesktopInput::UnicodeText(text));
    }

    /// Queues a special key combination (e.g. Ctrl+Alt+Del): presses each key in
    /// order, then releases them in reverse order.
    pub fn push_combo(&mut self, keys: &[KeyCodes]) {
        for &codes in keys {
            self.push_key(codes, true);
        }
        for &codes in keys.iter().rev() {
            self.push_key(codes, false);
        }
    }

    /// Appends the releases for everything the queue still believes is held.
    ///
    /// Returns how many events that added. Keys are released in the reverse order
    /// they went down, and the pointer is released last, so a remote side that
    /// tracks modifiers per key sees each one let go before the button that may
    /// have started a drag.
    pub fn release_all(&mut self) -> usize {
        self.motion_tail = false;
        if self.keys.is_empty() && !self.buttons.any_button() {
            return 0;
        }
        let mut added = 0;
        while let Some(codes) = self.keys.pop() {
            self.queued
                .push_back(DesktopInput::Key { codes, down: false });
            added += 1;
        }
        if self.buttons.any_button() {
            let (x, y) = self.position;
            self.buttons = Buttons::none();
            self.queued.push_back(DesktopInput::Pointer {
                x,
                y,
                buttons: self.buttons,
            });
            added += 1;
        }
        added
    }

    /// Sends everything that is waiting, in order.
    ///
    /// The queue is drained first and refilled only with what could not be sent,
    /// so a link that fails half way through keeps the rest in the order it had
    /// instead of losing it. Returns how many events reached the link.
    pub fn flush(&mut self, link: &dyn DesktopLink) -> Result<usize, LinkError> {
        let mut pending = std::mem::take(&mut self.queued);
        let mut sent = 0;
        let mut failure = None;
        while let Some(input) = pending.pop_front() {
            let result = match &input {
                DesktopInput::Key { codes, down } => link.key(*codes, *down),
                DesktopInput::UnicodeText(text) => link.unicode_text(text),
                DesktopInput::Pointer { x, y, buttons } => link.pointer(*x, *y, *buttons),
                DesktopInput::Clipboard(entries) => link.clipboard(entries),
            };
            match result {
                Ok(()) => sent += 1,
                Err(error) => {
                    // Retry temporary backpressure. A permanently refused
                    // clipboard/argument must not block every later key forever.
                    if !matches!(error, LinkError::Unavailable(_) | LinkError::Argument) {
                        pending.push_front(input);
                    }
                    failure = Some(error);
                    break;
                }
            }
        }
        self.queued = pending;
        match failure {
            Some(error) => Err(error),
            None => Ok(sent),
        }
    }
}

/// The left Shift key, which a shifted character needs around it.
pub const SHIFT_LEFT: KeyCodes = KeyCodes {
    scancode: 0x2a,
    keysym: 0xffe1,
    extended: false,
    shift: false,
};

/// The left Control key, which a shortcut such as Ctrl+V needs held around it.
pub const CONTROL_LEFT: KeyCodes = KeyCodes {
    scancode: 0x1d,
    keysym: 0xffe3,
    extended: false,
    shift: false,
};

/// The left Alt key.
pub const ALT_LEFT: KeyCodes = KeyCodes {
    scancode: 0x38,
    keysym: 0xffe9,
    extended: false,
    shift: false,
};

/// The Delete key.
pub const DELETE_KEY: KeyCodes = KeyCodes {
    scancode: 0x53,
    keysym: 0xffff,
    extended: true,
    shift: false,
};

/// The left Windows / Super key.
pub const SUPER_LEFT: KeyCodes = KeyCodes {
    scancode: 0x5b,
    keysym: 0xffeb,
    extended: true,
    shift: false,
};

/// The PrintScreen key.
pub const PRINT_SCREEN: KeyCodes = KeyCodes {
    scancode: 0x37,
    keysym: 0xff61,
    extended: true,
    shift: false,
};

/// The Tab key.
pub const TAB_KEY: KeyCodes = KeyCodes {
    scancode: 0x0f,
    keysym: 0xff09,
    extended: false,
    shift: false,
};

/// The F4 key.
pub const F4_KEY: KeyCodes = KeyCodes {
    scancode: 0x3e,
    keysym: 0xffc1,
    extended: false,
    shift: false,
};

/// The Escape key.
pub const ESCAPE_KEY: KeyCodes = KeyCodes {
    scancode: 0x01,
    keysym: 0xff1b,
    extended: false,
    shift: false,
};

/// The L key (used with Super/Win for Lock Screen).
pub const L_KEY: KeyCodes = KeyCodes {
    scancode: 0x26,
    keysym: 0x6c,
    extended: false,
    shift: false,
};

/// Special key combinations offered by the remote desktop toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecialKeyCombo {
    /// Ctrl+Alt+Del.
    CtrlAltDel,
    /// Alt+Tab.
    AltTab,
    /// Alt+F4.
    AltF4,
    /// Ctrl+Shift+Esc (Windows Task Manager).
    CtrlShiftEsc,
    /// Win+L (Lock Screen).
    LockScreen,
    /// Win / Super key.
    Win,
    /// PrintScreen key.
    PrintScreen,
}

impl SpecialKeyCombo {
    /// The key codes pressed in order (and released in reverse order) for this combo.
    #[must_use]
    pub fn keys(self) -> &'static [KeyCodes] {
        const CTRL_ALT_DEL: [KeyCodes; 3] = [CONTROL_LEFT, ALT_LEFT, DELETE_KEY];
        const ALT_TAB: [KeyCodes; 2] = [ALT_LEFT, TAB_KEY];
        const ALT_F4: [KeyCodes; 2] = [ALT_LEFT, F4_KEY];
        const CTRL_SHIFT_ESC: [KeyCodes; 3] = [CONTROL_LEFT, SHIFT_LEFT, ESCAPE_KEY];
        const LOCK_SCREEN: [KeyCodes; 2] = [SUPER_LEFT, L_KEY];
        const WIN: [KeyCodes; 1] = [SUPER_LEFT];
        const PRINT: [KeyCodes; 1] = [PRINT_SCREEN];
        match self {
            Self::CtrlAltDel => &CTRL_ALT_DEL,
            Self::AltTab => &ALT_TAB,
            Self::AltF4 => &ALT_F4,
            Self::CtrlShiftEsc => &CTRL_SHIFT_ESC,
            Self::LockScreen => &LOCK_SCREEN,
            Self::Win => &WIN,
            Self::PrintScreen => &PRINT,
        }
    }
}

/// Maximum number of characters typed in a single "Type clipboard as keystrokes" run.
pub const MAX_TYPE_CLIPBOARD_CHARS: usize = 4096;

/// Validated, normalized text prepared for chunked "Type clipboard as keystrokes" streaming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardTypePlan {
    /// Normalized characters ready to stream (CRLF/CR collapsed to LF, unsupported control chars removed).
    pub chars: Vec<char>,
    /// Whether the clipboard text exceeded [`MAX_TYPE_CLIPBOARD_CHARS`] and was truncated.
    pub truncated: bool,
    /// Number of unsupported control characters skipped during normalization.
    pub skipped_control: usize,
}

/// Reason a clipboard payload cannot be typed as keystrokes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardTypeError {
    /// Clipboard is empty or contains only untypable control characters.
    Empty,
}

/// Normalizes raw clipboard text for safe remote desktop keystroke simulation:
/// collapses `\r\n` and `\r` to `\n`, drops non-`\n`/non-`\t` ASCII control characters,
/// and caps the payload at [`MAX_TYPE_CLIPBOARD_CHARS`].
pub fn prepare_clipboard_type_text(raw: &str) -> Result<ClipboardTypePlan, ClipboardTypeError> {
    let mut chars = Vec::new();
    let mut skipped_control = 0usize;
    let mut truncated = false;
    let mut iter = raw.chars().peekable();
    while let Some(ch) = iter.next() {
        let mapped = if ch == '\r' {
            if iter.peek() == Some(&'\n') {
                let _ = iter.next();
            }
            '\n'
        } else if ch == '\n' || ch == '\t' {
            ch
        } else if (ch as u32) < 0x20 || ch == '\x7f' {
            skipped_control += 1;
            continue;
        } else {
            ch
        };
        if chars.len() >= MAX_TYPE_CLIPBOARD_CHARS {
            truncated = true;
            break;
        }
        chars.push(mapped);
    }
    if chars.is_empty() {
        return Err(ClipboardTypeError::Empty);
    }
    Ok(ClipboardTypePlan {
        chars,
        truncated,
        skipped_control,
    })
}

/// The key codes for a key the window reported, or None for a key this build does
/// not translate.
///
/// The names are the ones GPUI produces - lower case letters, digits, the literal
/// character for punctuation, and the platform's name for everything else - so the
/// table is the one place the surface decides what a key means.
#[must_use]
pub fn key_codes(key: &str) -> Option<KeyCodes> {
    let named = |scancode: u32, keysym: u32, extended: bool| {
        Some(KeyCodes {
            scancode,
            keysym,
            extended,
            shift: false,
        })
    };
    match key {
        "escape" => return named(0x01, 0xff1b, false),
        "tab" => return named(0x0f, 0xff09, false),
        "enter" => return named(0x1c, 0xff0d, false),
        "backspace" => return named(0x0e, 0xff08, false),
        "delete" => return named(0x53, 0xffff, true),
        "insert" => return named(0x52, 0xff63, true),
        "home" => return named(0x47, 0xff50, true),
        "end" => return named(0x4f, 0xff57, true),
        "pageup" => return named(0x49, 0xff55, true),
        "pagedown" => return named(0x51, 0xff56, true),
        "left" => return named(0x4b, 0xff51, true),
        "right" => return named(0x4d, 0xff53, true),
        "up" => return named(0x48, 0xff52, true),
        "down" => return named(0x50, 0xff54, true),
        "space" => return named(0x39, 0x20, false),
        "capslock" => return named(0x3a, 0xffe5, false),
        "shift" => return Some(SHIFT_LEFT),
        "control" | "ctrl" => return Some(CONTROL_LEFT),
        "alt" | "option" => return Some(ALT_LEFT),
        "platform" | "cmd" | "super" | "win" | "meta" => {
            return named(0x5b, 0xffeb, true);
        }
        // The numeric keypad reports its own names, and RFB has its own keysyms
        // for them so a server does not have to guess from Num Lock.
        "numpad0" => return named(0x52, 0xffb0, false),
        "numpad1" => return named(0x4f, 0xffb1, false),
        "numpad2" => return named(0x50, 0xffb2, false),
        "numpad3" => return named(0x51, 0xffb3, false),
        "numpad4" => return named(0x4b, 0xffb4, false),
        "numpad5" => return named(0x4c, 0xffb5, false),
        "numpad6" => return named(0x4d, 0xffb6, false),
        "numpad7" => return named(0x47, 0xffb7, false),
        "numpad8" => return named(0x48, 0xffb8, false),
        "numpad9" => return named(0x49, 0xffb9, false),
        "numpadmultiply" => return named(0x37, 0xffaa, false),
        "numpadadd" => return named(0x4e, 0xffab, false),
        "numpadsubtract" => return named(0x4a, 0xffad, false),
        "numpaddecimal" => return named(0x53, 0xffae, false),
        "numpaddivide" => return named(0x35, 0xffaf, true),
        "numpadenter" => return named(0x1c, 0xff8d, true),
        _ => {}
    }
    if let Some(index) = (1..=12u32).find(|index| key == format!("f{index}")) {
        let scancode = match index {
            1..=10 => 0x3a + index,
            11 => 0x57,
            _ => 0x58,
        };
        return named(scancode, 0xffbd + index, false);
    }
    // Letters: the scan code is the keyboard's own order, and the keysym is the
    // character's ASCII value.
    let mut characters = key.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        return None;
    }
    let lower = character.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        const LETTERS: [(char, u32); 26] = [
            ('q', 0x10),
            ('w', 0x11),
            ('e', 0x12),
            ('r', 0x13),
            ('t', 0x14),
            ('y', 0x15),
            ('u', 0x16),
            ('i', 0x17),
            ('o', 0x18),
            ('p', 0x19),
            ('a', 0x1e),
            ('s', 0x1f),
            ('d', 0x20),
            ('f', 0x21),
            ('g', 0x22),
            ('h', 0x23),
            ('j', 0x24),
            ('k', 0x25),
            ('l', 0x26),
            ('z', 0x2c),
            ('x', 0x2d),
            ('c', 0x2e),
            ('v', 0x2f),
            ('b', 0x30),
            ('n', 0x31),
            ('m', 0x32),
        ];
        let scancode = LETTERS.iter().find(|(letter, _)| *letter == lower)?.1;
        return Some(KeyCodes {
            scancode,
            keysym: u32::from(character),
            extended: false,
            shift: character.is_ascii_uppercase(),
        });
    }
    // Digits and the unshifted punctuation of a US layout, plus the character each
    // one produces with Shift held.
    const PLAIN: [(&str, u32, u32); 21] = [
        ("1", 0x02, 0x21),
        ("2", 0x03, 0x40),
        ("3", 0x04, 0x23),
        ("4", 0x05, 0x24),
        ("5", 0x06, 0x25),
        ("6", 0x07, 0x5e),
        ("7", 0x08, 0x26),
        ("8", 0x09, 0x2a),
        ("9", 0x0a, 0x28),
        ("0", 0x0b, 0x29),
        ("-", 0x0c, 0x5f),
        ("=", 0x0d, 0x2b),
        ("[", 0x1a, 0x7b),
        ("]", 0x1b, 0x7d),
        (";", 0x27, 0x3a),
        ("'", 0x28, 0x22),
        ("`", 0x29, 0x7e),
        ("\\", 0x2b, 0x7c),
        (",", 0x33, 0x3c),
        (".", 0x34, 0x3e),
        ("/", 0x35, 0x3f),
    ];
    let text = character.to_string();
    for (plain, scancode, shifted) in PLAIN {
        if text == plain {
            return Some(KeyCodes {
                scancode,
                keysym: u32::from(character),
                extended: false,
                shift: false,
            });
        }
        if u32::from(character) == shifted {
            return Some(KeyCodes {
                scancode,
                keysym: u32::from(character),
                extended: false,
                shift: true,
            });
        }
    }
    None
}

/// How the picture is scaled into the space the window gives it (R18).
///
/// The ladder is fixed instead of free: every step is a value a user can name in
/// the status line, and Fit is the state a pane starts in. A step above Fit makes
/// the picture larger than the space it is drawn in, which is why a zoomed picture
/// is panned rather than silently cropped - see [content_rect_in].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DesktopZoom {
    /// The whole desktop, as large as it fits without cropping (the default).
    #[default]
    Fit,
    /// A fixed percentage of the remote pixels.
    Percent(u16),
}

impl DesktopZoom {
    /// Every step of the ladder, smallest first.
    pub const LADDER: [u16; 5] = [50, 75, 100, 150, 200];

    /// The next step in, when there is one.
    #[must_use]
    pub fn zoomed_in(self) -> Self {
        match self {
            // Coming from Fit, the largest step is the useful one: the user asked
            // for a bigger picture, not for the first rung of a ladder.
            Self::Fit => Self::Percent(Self::LADDER[Self::LADDER.len() - 1]),
            Self::Percent(current) => Self::Percent(
                Self::LADDER
                    .iter()
                    .copied()
                    .find(|step| *step > current)
                    .unwrap_or(current),
            ),
        }
    }

    /// The next step out, which is Fit once the smallest step is passed.
    #[must_use]
    pub fn zoomed_out(self) -> Self {
        match self {
            Self::Fit => Self::Fit,
            Self::Percent(current) => Self::LADDER
                .iter()
                .copied()
                .rev()
                .find(|step| *step < current)
                .map_or(Self::Fit, Self::Percent),
        }
    }

    /// Whether this is the fit-the-window step.
    #[must_use]
    pub fn is_fit(self) -> bool {
        matches!(self, Self::Fit)
    }

    /// The percentage of the remote pixels, when this step names one.
    #[must_use]
    pub fn percent(self) -> Option<u16> {
        match self {
            Self::Fit => None,
            Self::Percent(percent) => Some(percent),
        }
    }
}

/// The rectangle a desktop of that size fills inside a viewport.
///
/// Asked of GPUI's own ObjectFit, so the pixel the window draws and the pixel the
/// pointer is mapped through cannot disagree: the image is drawn with
/// ObjectFit::Contain, and this is that same fit's geometry. This is the Fit step
/// of [DesktopZoom].
#[must_use]
pub fn content_rect(viewport: Bounds<Pixels>, desktop: (u32, u32)) -> Bounds<Pixels> {
    if desktop.0 == 0 || desktop.1 == 0 {
        return viewport;
    }
    ObjectFit::Contain.get_bounds(
        viewport,
        size(
            gpui::DevicePixels(desktop.0 as i32),
            gpui::DevicePixels(desktop.1 as i32),
        ),
    )
}

/// The rectangle a desktop is drawn in at a zoom step, panned by that many pixels.
///
/// Fit is [content_rect]. A percentage draws the remote pixels at a fixed size and
/// centres the result in the viewport; a picture larger than the viewport is
/// cropped by it, and the pan is clamped so the picture always covers the viewport
/// and never leaves a gap beside itself.
#[must_use]
pub fn content_rect_in(
    viewport: Bounds<Pixels>,
    desktop: (u32, u32),
    zoom: DesktopZoom,
    pan: (f32, f32),
) -> Bounds<Pixels> {
    let DesktopZoom::Percent(percent) = zoom else {
        return content_rect(viewport, desktop);
    };
    if desktop.0 == 0 || desktop.1 == 0 {
        return viewport;
    }
    let factor = f32::from(percent) / 100.0;
    let width = desktop.0 as f32 * factor;
    let height = desktop.1 as f32 * factor;
    let (pan_x, pan_y) = clamp_pan(viewport, (width, height), pan);
    Bounds {
        origin: gpui::point(
            viewport.origin.x + (viewport.size.width - px(width)) / 2.0 + px(pan_x),
            viewport.origin.y + (viewport.size.height - px(height)) / 2.0 + px(pan_y),
        ),
        size: size(px(width), px(height)),
    }
}

/// How far a picture of that size may be panned inside a viewport.
///
/// The bound is the overhang on each axis: a picture smaller than the viewport
/// cannot move at all, and one larger than it covers the viewport everywhere
/// between the two limits. Half of it is the offset from the centred position.
#[must_use]
pub fn clamp_pan(viewport: Bounds<Pixels>, picture: (f32, f32), pan: (f32, f32)) -> (f32, f32) {
    let limit = |space: f32, extent: f32| ((extent - space).max(0.0)) / 2.0;
    let x = limit(f32::from(viewport.size.width), picture.0);
    let y = limit(f32::from(viewport.size.height), picture.1);
    (pan.0.clamp(-x, x), pan.1.clamp(-y, y))
}

/// The remote pixel under a window position, or None when the position is in the
/// letterbox around the picture.
///
/// This is the inverse of content_rect_in: the same offset and the same scale, so
/// a click on the drawn pixel reports the remote pixel that was drawn there. It
/// stays true at every zoom step and under any pan, which is what makes the
/// pointer usable while the picture is scaled or the window is full screen.
#[must_use]
pub fn to_remote_in(
    viewport: Bounds<Pixels>,
    desktop: (u32, u32),
    zoom: DesktopZoom,
    pan: (f32, f32),
    position: gpui::Point<Pixels>,
) -> Option<(u16, u16)> {
    if desktop.0 == 0 || desktop.1 == 0 || viewport.size.width <= px(0.0) {
        return None;
    }
    let rect = content_rect_in(viewport, desktop, zoom, pan);
    if !rect.contains(&position) {
        return None;
    }
    let scale_x = f32::from(rect.size.width) / desktop.0 as f32;
    let scale_y = f32::from(rect.size.height) / desktop.1 as f32;
    if scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    let x = (f32::from(position.x) - f32::from(rect.origin.x)) / scale_x;
    let y = (f32::from(position.y) - f32::from(rect.origin.y)) / scale_y;
    let x = x.floor().clamp(0.0, (desktop.0 - 1) as f32) as u16;
    let y = y.floor().clamp(0.0, (desktop.1 - 1) as f32) as u16;
    Some((x, y))
}

/// The remote pixel under a window position at the Fit step.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn to_remote(
    viewport: Bounds<Pixels>,
    desktop: (u32, u32),
    position: gpui::Point<Pixels>,
) -> Option<(u16, u16)> {
    to_remote_in(viewport, desktop, DesktopZoom::Fit, (0.0, 0.0), position)
}

/// Logical vertical band along the top edge of the viewport that reveals the
/// hidden desktop toolbar when the pointer approaches the top-center (R2).
pub const CONTROLS_REVEAL_TOP_BAND: f32 = 12.0;

/// Maximum half-width of the top-center reveal hotzone, in logical pixels (R2).
pub const CONTROLS_REVEAL_CENTER_HALF_WIDTH: f32 = 180.0;

/// Whether a window position lies inside the top-center reveal hotzone of the
/// desktop viewport (R2).
///
/// Evaluated purely from `on_mouse_move` coordinates so a hidden toolbar leaves
/// zero hitboxes in the element tree and clicks pass straight through to the
/// remote desktop.
#[must_use]
pub fn in_controls_reveal_zone(viewport: Bounds<Pixels>, position: gpui::Point<Pixels>) -> bool {
    if viewport.size.width <= px(0.0) || viewport.size.height <= px(0.0) {
        return false;
    }
    let top_offset = f32::from(position.y - viewport.top());
    if !(0.0..=CONTROLS_REVEAL_TOP_BAND).contains(&top_offset) {
        return false;
    }
    let center_x = f32::from(viewport.left() + viewport.size.width / 2.0);
    let half_width = (f32::from(viewport.size.width) * 0.25).min(CONTROLS_REVEAL_CENTER_HALF_WIDTH);
    (f32::from(position.x) - center_x).abs() <= half_width
}

/// One protocol implementation, behind the seam the surface talks to.
///
/// Implemented by [NativeLink] over the shim, and by a script in the tests. The
/// surface never learns which one it holds.
pub trait DesktopLink: Send + 'static {
    /// Dials the endpoint. Called once, before any input.
    fn connect(&mut self) -> Result<(), LinkError>;
    /// Takes every event that arrived since the last call, in protocol order.
    fn drain(&mut self) -> Vec<LinkEvent>;
    /// Sends one key press or release.
    fn key(&self, codes: KeyCodes, down: bool) -> Result<(), LinkError>;
    /// Sends Unicode text (from IME commits or non-US keyboard layouts).
    fn unicode_text(&self, text: &str) -> Result<(), LinkError>;
    /// Sends one pointer state.
    fn pointer(&self, x: u16, y: u16, buttons: Buttons) -> Result<(), LinkError>;
    /// Offers this computer's clipboard to the peer; the newest offer wins.
    fn clipboard(&self, entries: &[ClipboardEntry]) -> Result<(), LinkError>;
    /// Answers a certificate question.
    fn answer_certificate(&self, request_id: u32, accept: bool) -> Result<(), LinkError>;
    /// Tells the protocol the window changed size.
    fn resize(&self, width: u32, height: u32, percent: u32) -> Result<(), LinkError>;
    /// Mutes or unmutes remote desktop audio playback (R8).
    fn set_audio_muted(&self, _muted: bool) -> Result<(), LinkError> {
        Err(LinkError::Unavailable("audio unavailable".to_owned()))
    }
    /// Stops the worker and releases what it owns. Safe to call twice.
    fn shutdown(&mut self);
    /// Why the proxy in front of the server could not carry the connection, when
    /// the connection has a proxy and it failed (R5). A link without one has none.
    fn proxy_failure(&self) -> Option<shellune_ssh::ConnectError> {
        None
    }
}

/// The native link: one shim handle and the queue it feeds.
pub struct NativeLink {
    client: shellune_desktop::DesktopClient,
    /// The loopback bridge to the proxy, while the connection has one (R5). It lives
    /// exactly as long as the link and closes with it.
    bridge: Option<crate::app::proxy_bridge::ProxyBridge>,
}

impl NativeLink {
    /// Opens a handle for a target and dials it.
    ///
    /// The password is passed straight through and is not stored: an attempt that
    /// fails leaves no copy of it behind in this value.
    ///
    /// A target with a proxy is dialled through a loopback bridge to that proxy that
    /// carries only this attempt's own dials (R5, [`crate::app::proxy_bridge`]): the
    /// client connects to the bridge, while the certificate check,
    /// CredSSP and every name the session reports keep the server's own host.
    /// `proxy_secret` is the proxy user's password, read from the vault.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        target: &DesktopTarget,
        password: Option<&str>,
        proxy_secret: Option<shellune_core::SecretString>,
        pin: Option<&str>,
        percent: u32,
        width: u32,
        height: u32,
    ) -> Result<Self, LinkError> {
        let protocol = match target.protocol() {
            ProtocolKind::Rdp => shellune_desktop::Protocol::Rdp,
            ProtocolKind::Vnc => shellune_desktop::Protocol::Vnc,
            _ => return Err(LinkError::Argument),
        };
        let mut client = shellune_desktop::DesktopClient::new(protocol).map_err(native_error)?;
        client.set_certificate_pin(pin);
        client.set_display_scale(percent).map_err(native_error)?;
        client
            .set_server(target.address(), target.port())
            .map_err(native_error)?;
        client
            .set_credentials(target.user(), password, target.domain())
            .map_err(native_error)?;
        client
            .set_size(width.max(1), height.max(1))
            .map_err(native_error)?;
        // The clipboard is shared unless the connection turned it off (R6); off
        // means the backend neither receives nor sends anything.
        client
            .set_clipboard(target.clipboard())
            .map_err(native_error)?;
        // Remote audio playback is off by default (R8).
        client.set_audio(target.audio()).map_err(native_error)?;
        if target.protocol() == ProtocolKind::Rdp {
            // The folder is offered as one drive; a folder that cannot be offered
            // is reported as a notice and the session connects without it (R5).
            client
                .set_drive(shellune_desktop::DRIVE_NAME, target.drive_folder())
                .map_err(native_error)?;
        }
        if target.protocol() == ProtocolKind::Vnc {
            // The mask is what the connection insists on: a VNC connection set to
            // the server's default asks for the two types that need no TLS backend
            // and says so in the status; one set to encrypted-only asks for TLS and
            // VeNCrypt and fails instead of falling back to a weaker type.
            let mask = match target.security() {
                VncSecurity::Automatic => shellune_desktop::VncSecurity::DEFAULT,
                VncSecurity::EncryptedOnly => {
                    shellune_desktop::VncSecurity::TLS.with(shellune_desktop::VncSecurity::VENCRYPT)
                }
            };
            client.set_vnc_security(mask).map_err(native_error)?;
            // Four bytes per pixel is the only depth the shim delivers, and it says
            // so rather than silently accepting a depth it never produces.
            client.set_vnc_colour_depth(4).map_err(native_error)?;
        }
        let bridge = match target.proxy() {
            Some(proxy) => {
                let bridge = crate::app::proxy_bridge::ProxyBridge::open(
                    crate::app::proxy_bridge::BridgeRoute {
                        proxy: proxy.clone(),
                        secret: proxy_secret,
                        target_host: target.address().to_owned(),
                        target_port: target.port(),
                        timeout: crate::app::proxy_bridge::PROXY_DIAL_TIMEOUT,
                        dials: crate::app::proxy_bridge::dials_per_attempt(target.protocol()),
                    },
                )
                .map_err(|error| {
                    LinkError::Bridge(crate::app::copy::fill(
                        crate::app::copy::proxy().bridge_failed,
                        &[("reason", &error.to_string())],
                    ))
                })?;
                client
                    .set_dial_override(Some(bridge.address()))
                    .map_err(native_error)?;
                Some(bridge)
            }
            None => None,
        };
        client.connect().map_err(native_error)?;
        Ok(Self { client, bridge })
    }
}

impl DesktopLink for NativeLink {
    fn connect(&mut self) -> Result<(), LinkError> {
        // The handle was already dialled in open, which is the only place where the
        // address, the credentials and the size are known together.
        Ok(())
    }

    fn drain(&mut self) -> Vec<LinkEvent> {
        self.client
            .track_state()
            .into_iter()
            .filter_map(native_event)
            .collect()
    }

    fn key(&self, codes: KeyCodes, down: bool) -> Result<(), LinkError> {
        self.client
            .key(codes.scancode, codes.keysym, down, codes.extended)
            .map_err(native_error)
    }

    fn unicode_text(&self, text: &str) -> Result<(), LinkError> {
        self.client.unicode_text(text).map_err(native_error)
    }

    fn pointer(&self, x: u16, y: u16, buttons: Buttons) -> Result<(), LinkError> {
        let mut mask = shellune_desktop::PointerButtons(0);
        for (bit, button) in [
            (Buttons::LEFT, shellune_desktop::PointerButtons::LEFT),
            (Buttons::MIDDLE, shellune_desktop::PointerButtons::MIDDLE),
            (Buttons::RIGHT, shellune_desktop::PointerButtons::RIGHT),
            (
                Buttons::WHEEL_UP,
                shellune_desktop::PointerButtons::WHEEL_UP,
            ),
            (
                Buttons::WHEEL_DOWN,
                shellune_desktop::PointerButtons::WHEEL_DOWN,
            ),
            (
                Buttons::WHEEL_LEFT,
                shellune_desktop::PointerButtons::WHEEL_LEFT,
            ),
            (
                Buttons::WHEEL_RIGHT,
                shellune_desktop::PointerButtons::WHEEL_RIGHT,
            ),
        ] {
            if buttons.contains(bit) {
                mask = mask.with(button);
            }
        }
        self.client.pointer(x, y, mask).map_err(native_error)
    }

    fn clipboard(&self, entries: &[ClipboardEntry]) -> Result<(), LinkError> {
        self.client.push_clipboard(entries).map_err(native_error)
    }

    fn answer_certificate(&self, request_id: u32, accept: bool) -> Result<(), LinkError> {
        self.client
            .answer_certificate(request_id, accept)
            .map_err(native_error)
    }

    fn resize(&self, width: u32, height: u32, percent: u32) -> Result<(), LinkError> {
        self.client
            .resize_scaled(width, height, percent)
            .map_err(native_error)
    }

    fn set_audio_muted(&self, muted: bool) -> Result<(), LinkError> {
        self.client.set_audio_muted(muted).map_err(native_error)
    }

    fn shutdown(&mut self) {
        // Dropping the client cancels, detaches, waits and then frees; the handle is
        // not touched afterwards, so a second call has nothing left to do.
        let _ = self.client.cancel();
        // The bridge ends with the session (R5): its dial or copy stops now, and the
        // worker is joined when the link is dropped, off the window's thread.
        if let Some(bridge) = self.bridge.as_ref() {
            bridge.cancel();
        }
    }

    fn proxy_failure(&self) -> Option<shellune_ssh::ConnectError> {
        self.bridge
            .as_ref()
            .and_then(crate::app::proxy_bridge::ProxyBridge::failure)
    }
}

impl Drop for NativeLink {
    fn drop(&mut self) {
        let _ = self.client.cancel();
    }
}

fn native_error(error: shellune_desktop::Error) -> LinkError {
    match error {
        shellune_desktop::Error::Unavailable(reason) => LinkError::Unavailable(reason),
        shellune_desktop::Error::Argument => LinkError::Argument,
        shellune_desktop::Error::State => LinkError::State,
        shellune_desktop::Error::Timeout => LinkError::Timeout,
        shellune_desktop::Error::Aborted => LinkError::State,
        shellune_desktop::Error::Internal | shellune_desktop::Error::Abi(_) => LinkError::Internal,
    }
}

fn native_event(event: shellune_desktop::Event) -> Option<LinkEvent> {
    Some(match event {
        shellune_desktop::Event::State {
            state,
            failure,
            detail,
            reason,
        } => LinkEvent::State {
            state: match state {
                shellune_desktop::State::Idle => LinkState::Idle,
                shellune_desktop::State::Connecting => LinkState::Connecting,
                shellune_desktop::State::Connected => LinkState::Connected,
                shellune_desktop::State::Closing => LinkState::Closing,
                shellune_desktop::State::Closed => LinkState::Closed,
                shellune_desktop::State::Failed(_) => LinkState::Failed(native_failure(failure)),
            },
            failure: native_failure(failure),
            detail,
            reason,
        },
        shellune_desktop::Event::Pointer(shape) => LinkEvent::Pointer(shape),
        shellune_desktop::Event::FrameResize {
            width,
            height,
            retained,
        } => LinkEvent::FrameResize {
            size: (width, height),
            retained,
        },
        shellune_desktop::Event::Frame {
            x,
            y,
            width,
            height,
            desktop_width,
            desktop_height,
            stride,
            pixels,
        } => LinkEvent::Frame(Region {
            x,
            y,
            width,
            height,
            desktop_width,
            desktop_height,
            stride,
            pixels,
        }),
        shellune_desktop::Event::Certificate {
            request_id,
            host,
            subject,
            issuer,
            fingerprint,
            flags,
        } => LinkEvent::Certificate {
            request_id,
            host,
            subject,
            issuer,
            fingerprint,
            flags,
        },
        shellune_desktop::Event::Clipboard { entries } => {
            if entries.is_empty() {
                return None;
            }
            LinkEvent::Clipboard { entries }
        }
        shellune_desktop::Event::Notice { notice } => LinkEvent::Notice(notice),
        shellune_desktop::Event::AudioState(state) => LinkEvent::AudioState(state),
    })
}

fn native_failure(failure: shellune_desktop::Failure) -> LinkFailure {
    match failure {
        shellune_desktop::Failure::None => LinkFailure::None,
        shellune_desktop::Failure::Connect => LinkFailure::Connect,
        shellune_desktop::Failure::Tls => LinkFailure::Tls,
        shellune_desktop::Failure::CredentialsRequired => LinkFailure::CredentialsRequired,
        shellune_desktop::Failure::Authentication => LinkFailure::Authentication,
        shellune_desktop::Failure::CertificateRejected => LinkFailure::CertificateRejected,
        shellune_desktop::Failure::UnsupportedSecurity => LinkFailure::UnsupportedSecurity,
        shellune_desktop::Failure::ProtocolFailure => LinkFailure::Protocol,
        shellune_desktop::Failure::Io => LinkFailure::Io,
        shellune_desktop::Failure::Cancelled => LinkFailure::Cancelled,
        shellune_desktop::Failure::RemoteClosed => LinkFailure::RemoteClosed,
        shellune_desktop::Failure::Limit => LinkFailure::Limit,
        shellune_desktop::Failure::Internal => LinkFailure::Internal,
        shellune_desktop::Failure::Unknown(code) => LinkFailure::Unknown(code),
    }
}

/// The text a status line adds about encryption (R19).
///
/// A VNC session set to the server's default is reported as what it is - a
/// connection that may negotiate an unencrypted type - and never as secure. Only a
/// connection that insisted on TLS or VeNCrypt is described as encrypted, and even
/// then only because it asked to be.
#[must_use]
pub fn encryption_note(target: &DesktopTarget) -> &'static str {
    match target.protocol() {
        ProtocolKind::Vnc if target.requires_encryption() => {
            "TLS or VeNCrypt required; an unencrypted server is refused"
        }
        ProtocolKind::Vnc => "not encrypted: the server's own security type is used",
        _ => "standard RDP security",
    }
}

/// A link whose events and inputs come from a script, for the tests that prove the
/// surface's ordering and release rules without an endpoint, and for the capture that
/// photographs the chrome of a session no server on this machine can produce.
#[cfg(any(test, feature = "ui-capture"))]
#[cfg_attr(not(test), allow(dead_code))]
pub mod scripted {
    use super::{
        Buttons, ClipboardEntry, DesktopInput, DesktopLink, KeyCodes, LinkError, LinkEvent, Region,
    };
    use std::sync::{Arc, Mutex};

    /// What a scripted link recorded.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct Log {
        /// Every input the surface sent, in order.
        pub inputs: Vec<DesktopInput>,
        /// How often the worker was shut down.
        pub shutdowns: usize,
        /// Certificate answers as (request, accepted).
        pub answers: Vec<(u32, bool)>,
        /// Sizes the surface asked for.
        pub resizes: Vec<(u32, u32, u32)>,
        /// Every clipboard offer the surface sent to the peer, in order.
        pub clipboard: Vec<Vec<ClipboardEntry>>,
        /// Every audio mute state change sent by the toolbar, in order (R8).
        pub audio_muted: Vec<bool>,
    }

    /// The queue a scripted link reads, so a test can hand the pane more events
    /// after it has started - a second frame, a failure - the way a live peer does.
    #[derive(Clone)]
    pub struct ScriptedFeed {
        events: Arc<Mutex<Vec<LinkEvent>>>,
    }

    impl ScriptedFeed {
        /// Appends events to what the link will report on its next drain.
        pub fn feed(&self, mut events: Vec<LinkEvent>) {
            let mut queue = match self.events.lock() {
                Ok(queue) => queue,
                Err(poisoned) => poisoned.into_inner(),
            };
            queue.append(&mut events);
        }
    }

    /// A link backed by a queue and a log.
    pub struct ScriptedLink {
        events: Arc<Mutex<Vec<LinkEvent>>>,
        log: Arc<Mutex<Log>>,
        /// When set, every send fails with this error.
        fail: Option<LinkError>,
        /// What the link reports as its proxy's failure (R5).
        proxy_failure: Option<shellune_ssh::ConnectError>,
    }

    impl ScriptedLink {
        /// A link that will report these events, in this order.
        pub fn new(events: Vec<LinkEvent>) -> (Self, Arc<Mutex<Log>>) {
            let log = Arc::new(Mutex::new(Log::default()));
            (
                Self {
                    events: Arc::new(Mutex::new(events)),
                    log: log.clone(),
                    fail: None,
                    proxy_failure: None,
                },
                log,
            )
        }

        /// A link that reports these events and then fails every send.
        pub fn failing_after(events: Vec<LinkEvent>, error: LinkError) -> (Self, Arc<Mutex<Log>>) {
            let (mut link, log) = Self::new(events);
            link.fail = Some(error);
            (link, log)
        }

        /// A handle that can add events after the pane has started.
        pub fn feed(&self) -> ScriptedFeed {
            ScriptedFeed {
                events: self.events.clone(),
            }
        }

        fn record(&self, input: DesktopInput) -> Result<(), LinkError> {
            if let Some(error) = &self.fail {
                return Err(error.clone());
            }
            let mut log = match self.log.lock() {
                Ok(log) => log,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let DesktopInput::Clipboard(entries) = &input {
                log.clipboard.push(entries.clone());
            }
            log.inputs.push(input);
            Ok(())
        }
    }

    impl DesktopLink for ScriptedLink {
        fn connect(&mut self) -> Result<(), LinkError> {
            Ok(())
        }

        fn drain(&mut self) -> Vec<LinkEvent> {
            match self.events.lock() {
                Ok(mut queue) => std::mem::take(&mut *queue),
                Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
            }
        }

        fn key(&self, codes: KeyCodes, down: bool) -> Result<(), LinkError> {
            self.record(DesktopInput::Key { codes, down })
        }

        fn unicode_text(&self, text: &str) -> Result<(), LinkError> {
            self.record(DesktopInput::UnicodeText(text.to_owned()))
        }

        fn pointer(&self, x: u16, y: u16, buttons: Buttons) -> Result<(), LinkError> {
            self.record(DesktopInput::Pointer { x, y, buttons })
        }

        fn clipboard(&self, entries: &[ClipboardEntry]) -> Result<(), LinkError> {
            self.record(DesktopInput::Clipboard(entries.to_vec()))
        }

        fn answer_certificate(&self, request_id: u32, accept: bool) -> Result<(), LinkError> {
            let mut log = match self.log.lock() {
                Ok(log) => log,
                Err(poisoned) => poisoned.into_inner(),
            };
            log.answers.push((request_id, accept));
            Ok(())
        }

        fn resize(&self, width: u32, height: u32, percent: u32) -> Result<(), LinkError> {
            let mut log = match self.log.lock() {
                Ok(log) => log,
                Err(poisoned) => poisoned.into_inner(),
            };
            log.resizes.push((width, height, percent));
            Ok(())
        }

        fn set_audio_muted(&self, muted: bool) -> Result<(), LinkError> {
            if let Some(error) = &self.fail {
                return Err(error.clone());
            }
            let mut log = match self.log.lock() {
                Ok(log) => log,
                Err(poisoned) => poisoned.into_inner(),
            };
            log.audio_muted.push(muted);
            Ok(())
        }

        fn shutdown(&mut self) {
            let mut log = match self.log.lock() {
                Ok(log) => log,
                Err(poisoned) => poisoned.into_inner(),
            };
            log.shutdowns += 1;
        }

        fn proxy_failure(&self) -> Option<shellune_ssh::ConnectError> {
            self.proxy_failure.clone()
        }
    }

    /// A region of one colour, for the ordering tests.
    pub fn solid(
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        desktop: (u32, u32),
        bgra: [u8; 4],
    ) -> Region {
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..width * height {
            pixels.extend_from_slice(&bgra);
        }
        Region {
            x,
            y,
            width,
            height,
            desktop_width: desktop.0,
            desktop_height: desktop.1,
            stride: width as u32 * 4,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn viewport(width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(width), px(height)),
        }
    }

    #[test]
    fn a_pointer_names_the_remote_pixel_drawn_under_it() {
        use DesktopZoom::{Fit, Percent};
        type Pair = (f32, f32);
        struct Case(
            &'static str,
            Pair,
            (u32, u32),
            DesktopZoom,
            Pair,
            Pair,
            Option<(u16, u16)>,
        );
        let (square, wide) = ((1000.0, 1000.0), (800.0, 600.0));
        let (land, tall) = ((1600, 900), (800, 1200));
        let (still, moved) = ((0.0, 0.0), (200.0, 100.0));
        let twice = Percent(200);
        let half = Percent(50);
        let cases = [
            Case(
                "letterbox, centre",
                square,
                land,
                Fit,
                still,
                (500.0, 500.0),
                Some((800, 450)),
            ),
            Case(
                "letterbox, last pixel",
                square,
                land,
                Fit,
                still,
                (999.5, 780.75),
                Some((1599, 899)),
            ),
            Case(
                "above the picture",
                square,
                land,
                Fit,
                still,
                (500.0, 10.0),
                None,
            ),
            Case(
                "below the picture",
                square,
                land,
                Fit,
                still,
                (500.0, 990.0),
                None,
            ),
            Case(
                "pillarbox, centre",
                square,
                tall,
                Fit,
                still,
                (500.0, 500.0),
                Some((400, 600)),
            ),
            Case(
                "left of the picture",
                square,
                tall,
                Fit,
                still,
                (100.0, 0.0),
                None,
            ),
            Case(
                "200%, centre",
                wide,
                land,
                twice,
                still,
                (400.0, 300.0),
                Some((800, 450)),
            ),
            Case(
                "200%, moved",
                wide,
                land,
                twice,
                moved,
                (400.0, 300.0),
                Some((700, 400)),
            ),
            Case(
                "50%, centre",
                wide,
                land,
                half,
                still,
                (400.0, 300.0),
                Some((800, 450)),
            ),
            Case(
                "50%, above the picture",
                wide,
                land,
                half,
                still,
                (400.0, 10.0),
                None,
            ),
            Case(
                "no picture yet",
                wide,
                (0, 0),
                Fit,
                still,
                (10.0, 10.0),
                None,
            ),
        ];
        let mut failures = Vec::new();
        for Case(case, window, desktop, zoom, pan, at, expected) in cases {
            let named = to_remote_in(
                viewport(window.0, window.1),
                desktop,
                zoom,
                pan,
                point(px(at.0), px(at.1)),
            );
            if named != expected {
                failures.push(format!("{case}: {named:?}, expected {expected:?}"));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn a_picture_update_changes_only_its_own_rectangle_and_a_bad_one_changes_nothing() {
        let desktop = (4, 4);
        let base = scripted::solid(0, 0, 4, 4, desktop, [1, 2, 3, 255]);
        let mut narrow = scripted::solid(0, 0, 2, 1, desktop, [9; 4]);
        narrow.stride = 4;
        let mut short = scripted::solid(0, 0, 2, 2, desktop, [9; 4]);
        short.pixels.truncate(8);
        // The update, whether it is taken, and the first and the sixth pixel after it.
        let cases = [
            (
                "a part in the middle",
                scripted::solid(1, 1, 2, 2, desktop, [9, 8, 7, 255]),
                true,
                [1, 2, 3, 255],
                [9, 8, 7, 255],
            ),
            (
                "padding instead of alpha",
                scripted::solid(0, 0, 1, 1, desktop, [10, 20, 30, 0]),
                true,
                [10, 20, 30, 255],
                [1, 2, 3, 255],
            ),
            (
                "past the right edge",
                scripted::solid(3, 0, 2, 1, desktop, [9; 4]),
                false,
                [1, 2, 3, 255],
                [1, 2, 3, 255],
            ),
            (
                "a stride shorter than its row",
                narrow,
                false,
                [1, 2, 3, 255],
                [1, 2, 3, 255],
            ),
            (
                "fewer pixels than it says",
                short,
                false,
                [1, 2, 3, 255],
                [1, 2, 3, 255],
            ),
            (
                "a new desktop size",
                scripted::solid(0, 0, 3, 3, (3, 3), [7, 7, 7, 255]),
                true,
                [7, 7, 7, 255],
                [7, 7, 7, 255],
            ),
        ];
        let mut failures = Vec::new();
        for (case, update, taken, first, sixth) in cases {
            let mut surface = DesktopSurface::new();
            assert!(surface.apply(&base), "{case}: the first picture is taken");
            let answer = surface.apply(&update);
            let pixels = surface.pixels();
            if answer != taken || pixels[..4] != first || pixels[20..24] != sixth {
                failures.push(format!(
                    "{case}: taken {answer}, pixels {:?} and {:?}, expected {taken}, {first:?} and {sixth:?}",
                    &pixels[..4],
                    &pixels[20..24]
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn input_arrives_in_order_and_nothing_stays_held() {
        fn codes(name: &str) -> KeyCodes {
            key_codes(name).unwrap_or_else(|| panic!("{name} is a key"))
        }
        let key = |codes: KeyCodes, down: bool| DesktopInput::Key { codes, down };
        let pointer = |x, y, buttons| DesktopInput::Pointer { x, y, buttons };
        let left = Buttons::none().with(Buttons::LEFT);
        let none = Buttons::none();
        type Produce = fn(&mut InputQueue);
        let cases: [(&str, Produce, Vec<DesktopInput>); 6] = [
            (
                "keys, a click and the wheel",
                |queue| {
                    queue.push_key(codes("a"), true);
                    queue.push_pointer(10, 20, Buttons::none().with(Buttons::LEFT));
                    queue.push_key(codes("a"), false);
                    queue.push_pointer(10, 20, Buttons::none());
                    queue.push_wheel(10, 20, Buttons::WHEEL_UP);
                },
                vec![
                    key(codes("a"), true),
                    pointer(10, 20, left),
                    key(codes("a"), false),
                    pointer(10, 20, none),
                    pointer(10, 20, Buttons::WHEEL_UP),
                    pointer(10, 20, none),
                ],
            ),
            (
                "a long drag keeps where it began and ended",
                |queue| {
                    let left = Buttons::none().with(Buttons::LEFT);
                    for x in 1..10_000 {
                        queue.push_pointer(x, 2, left);
                    }
                    queue.push_pointer(10_000, 3, Buttons::none());
                },
                vec![
                    pointer(1, 2, left),
                    pointer(9_999, 2, left),
                    pointer(10_000, 3, none),
                ],
            ),
            (
                "a shifted character",
                |queue| {
                    queue.push_key(codes("!"), true);
                    queue.push_key(codes("!"), false);
                },
                vec![
                    key(SHIFT_LEFT, true),
                    key(codes("!"), true),
                    key(codes("!"), false),
                    key(SHIFT_LEFT, false),
                ],
            ),
            (
                "losing the focus releases what was held, once",
                |queue| {
                    queue.push_key(codes("control"), true);
                    queue.push_key(codes("shift"), true);
                    queue.push_pointer(40, 50, Buttons::none().with(Buttons::LEFT));
                    queue.release_all();
                    queue.release_all();
                },
                vec![
                    key(codes("control"), true),
                    key(codes("shift"), true),
                    pointer(40, 50, left),
                    key(codes("shift"), false),
                    key(codes("control"), false),
                    pointer(40, 50, none),
                ],
            ),
            (
                "committed text goes before the key typed after it",
                |queue| {
                    queue.push_unicode_text(String::new());
                    queue.push_unicode_text("你好，世界！".to_owned());
                    queue.push_key(codes("enter"), true);
                    queue.push_key(codes("enter"), false);
                },
                vec![
                    DesktopInput::UnicodeText("你好，世界！".to_owned()),
                    key(codes("enter"), true),
                    key(codes("enter"), false),
                ],
            ),
            (
                "Ctrl+Alt+Del releases in reverse",
                |queue| queue.push_combo(SpecialKeyCombo::CtrlAltDel.keys()),
                vec![
                    key(CONTROL_LEFT, true),
                    key(ALT_LEFT, true),
                    key(DELETE_KEY, true),
                    key(DELETE_KEY, false),
                    key(ALT_LEFT, false),
                    key(CONTROL_LEFT, false),
                ],
            ),
        ];
        let mut failures = Vec::new();
        for (case, produce, expected) in cases {
            let (link, log) = scripted::ScriptedLink::new(Vec::new());
            let mut queue = InputQueue::new();
            produce(&mut queue);
            let sent = queue.flush(&link);
            let arrived = log.lock().expect("the log is not poisoned").inputs.clone();
            if sent != Ok(expected.len()) || arrived != expected {
                failures.push(format!(
                    "{case}: flushed {sent:?} as {arrived:x?}, expected {expected:x?}"
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn an_ended_desktop_session_says_what_ended_it() {
        use LinkFailure as Link;
        use ProtocolKind::{Rdp, Vnc};
        type Expected = fn(&SessionFailure) -> bool;
        let cases: [(&str, Link, &str, ProtocolKind, bool, Expected); 5] = [
            (
                "a refused password",
                Link::Authentication,
                "",
                Rdp,
                false,
                |failure| *failure == SessionFailure::AuthenticationFailed,
            ),
            (
                "a rejected certificate",
                Link::CertificateRejected,
                "",
                Rdp,
                false,
                |failure| *failure == SessionFailure::HostKeyRejected,
            ),
            (
                "a security type this build lacks",
                Link::UnsupportedSecurity,
                "the server offered only security type 19",
                Vnc,
                false,
                |failure| {
                    failure
                        .to_string()
                        .contains("security type this build cannot negotiate")
                },
            ),
            (
                "never started",
                Link::Protocol,
                "read failed",
                Rdp,
                false,
                |failure| matches!(failure, SessionFailure::ConnectionFailed { .. }),
            ),
            (
                "a live session that stopped",
                Link::Io,
                "os error 997",
                Vnc,
                true,
                |failure| failure.to_string() == "VNC · desk:1 · os error 997",
            ),
        ];
        let mut failures = Vec::new();
        for (case, link, reason, protocol, live, expected) in cases {
            let failure = link.session_failure(reason, protocol, "desk:1", live);
            if !expected(&failure) {
                failures.push(format!("{case}: reported as {failure:?} ({failure})"));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }
}
