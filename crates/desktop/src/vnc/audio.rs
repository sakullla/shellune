//! VNC QEMU Audio extension (RFB pseudo-encoding `-259`, message `255` subtype `1`).
//!
//! Standard RFB carries no audio channel. In real QEMU/KVM, Proxmox, and libvirt
//! VNC servers (`ui/vnc.c`), advertising `-259` in `SetEncodings` enables the audio
//! feature without sending any pseudo-rectangle acknowledgment, and audio capture
//! only begins after the client sends `SetFormat` (`255, 1, 0, 2`) and `Enable`
//! (`255, 1, 0, 0`).
//!
//! Because RFB client messages carry no top-level length header, this client uses
//! an optimistic probe with a single-shot safe fallback:
//!
//! * When audio is enabled and not yet known to be unsupported, the initial setup
//!   sends `SetPixelFormat`, `SetEncodings(..., -259)`, QEMU Audio `SetFormat` +
//!   `Enable` (or `Disable` if initially muted), and a full
//!   `FramebufferUpdateRequest` in that wire order before publishing
//!   `State::Connected`.
//! * A server that supports QEMU Audio parses message `255` subtype `1` and answers
//!   the subsequent `FramebufferUpdateRequest` (and/or sends `Begin`/`Data`/`End`),
//!   confirming support without waiting for a `-259` pseudo-rectangle.
//! * A non-audio server (TigerVNC, RealVNC, x11vnc/LibVNCServer, wayvnc, or QEMU
//!   without audio) closes the connection on unknown message `255` subtype `1`
//!   before delivering a frame. The session loop catches that pre-frame disconnect,
//!   marks audio unsupported, and performs one clean reconnect without `-259` or
//!   `255/1`, publishing `State::Connected` and [`AudioState::UnsupportedByServer`].

use crate::Event;
use crate::audio::{AudioFormat, AudioPlayer, AudioSinkFactory, AudioState};
use std::sync::Arc;

/// RFB pseudo-encoding for QEMU Audio.
pub(super) const QEMU_AUDIO: i32 = -259;

/// RFB message type shared by QEMU client and server extensions.
pub(super) const MSG_QEMU: u8 = 255;
/// QEMU submessage type for audio.
pub(super) const SUBTYPE_AUDIO: u8 = 1;

/// Client-to-server QEMU Audio operations (`u16` big-endian).
pub(super) const CLIENT_OP_ENABLE: u16 = 0;
pub(super) const CLIENT_OP_DISABLE: u16 = 1;
pub(super) const CLIENT_OP_SET_FORMAT: u16 = 2;

/// Server-to-client QEMU Audio operations (`u16` big-endian).
pub(super) const SERVER_OP_END: u16 = 0;
pub(super) const SERVER_OP_BEGIN: u16 = 1;
pub(super) const SERVER_OP_DATA: u16 = 2;

/// QEMU Audio sample format identifier for unsigned 8-bit PCM.
const SAMPLE_FORMAT_U8: u8 = 0;
/// QEMU Audio sample format identifier for signed 16-bit little-endian PCM.
const SAMPLE_FORMAT_S16: u8 = 3;

/// Parsed server-to-client QEMU Audio message (`255`, subtype `1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QemuAudioEvent {
    Begin,
    End,
    Data(Vec<u8>),
}

/// Encodes a client `SetFormat` message (`255`, subtype `1`, op `2`).
pub(super) fn encode_set_format(format: AudioFormat) -> [u8; 10] {
    let sample_format = if format.bits_per_sample == 8 {
        SAMPLE_FORMAT_U8
    } else {
        SAMPLE_FORMAT_S16
    };
    let [op_hi, op_lo] = CLIENT_OP_SET_FORMAT.to_be_bytes();
    let [r0, r1, r2, r3] = format.sample_rate.to_be_bytes();
    [
        MSG_QEMU,
        SUBTYPE_AUDIO,
        op_hi,
        op_lo,
        sample_format,
        format.channels as u8,
        r0,
        r1,
        r2,
        r3,
    ]
}

/// Encodes a client `Enable` message (`255`, subtype `1`, op `0`).
pub(super) fn encode_enable() -> [u8; 4] {
    let [op_hi, op_lo] = CLIENT_OP_ENABLE.to_be_bytes();
    [MSG_QEMU, SUBTYPE_AUDIO, op_hi, op_lo]
}

/// Encodes a client `Disable` message (`255`, subtype `1`, op `1`).
pub(super) fn encode_disable() -> [u8; 4] {
    let [op_hi, op_lo] = CLIENT_OP_DISABLE.to_be_bytes();
    [MSG_QEMU, SUBTYPE_AUDIO, op_hi, op_lo]
}

pub(super) struct VncAudio {
    enabled: bool,
    unsupported: bool,
    muted: bool,
    negotiated: bool,
    format_sent: bool,
    stream_enabled: bool,
    saw_audio_stream: bool,
    format: AudioFormat,
    emit: crate::control::Emit,
    sink_factory: Arc<dyn AudioSinkFactory>,
    player: Option<AudioPlayer>,
    device_failed: Option<String>,
    state: AudioState,
}

impl VncAudio {
    pub(super) fn new(
        enabled: bool,
        muted: bool,
        unsupported: bool,
        emit: crate::control::Emit,
        sink_factory: Arc<dyn AudioSinkFactory>,
    ) -> Self {
        Self {
            enabled,
            unsupported,
            muted,
            negotiated: false,
            format_sent: false,
            stream_enabled: false,
            saw_audio_stream: false,
            format: AudioFormat::DEFAULT_PCM,
            emit,
            sink_factory,
            player: None,
            device_failed: None,
            state: AudioState::Disabled,
        }
    }

    /// Whether this connection attempt should advertise `-259` and optimistically
    /// probe QEMU Audio (`255/1`).
    pub(super) fn should_probe(&self) -> bool {
        self.enabled && !self.unsupported
    }

    pub(super) fn is_unsupported(&self) -> bool {
        self.enabled && self.unsupported
    }

    pub(super) fn is_muted(&self) -> bool {
        self.muted
    }

    /// Reports [`AudioState::UnsupportedByServer`] on the fallback connection
    /// after an optimistic probe was rejected.
    pub(super) fn report_unsupported(&mut self) {
        if self.enabled {
            self.unsupported = true;
            self.negotiated = false;
            self.stream_enabled = false;
            self.set_state(AudioState::UnsupportedByServer);
        }
    }

    /// Returns the optimistic QEMU Audio probe wire bytes (`SetFormat` + `Enable`,
    /// or `SetFormat` + `Disable` when starting muted) to send immediately after
    /// `SetEncodings(..., -259)` and before the initial `FramebufferUpdateRequest`.
    pub(super) fn begin_probe(&mut self) -> Vec<u8> {
        if !self.should_probe() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(14);
        if !self.format_sent {
            out.extend_from_slice(&encode_set_format(self.format));
            self.format_sent = true;
        }
        if self.muted {
            out.extend_from_slice(&encode_disable());
            self.stream_enabled = false;
        } else {
            out.extend_from_slice(&encode_enable());
            self.stream_enabled = true;
        }
        out
    }

    /// Confirms that the server survived the QEMU Audio probe (by answering the
    /// subsequent `FramebufferUpdateRequest` with pixels, sending a server `255/1`
    /// audio message, or sending a `-259` pseudo-rectangle).
    ///
    /// Transitions immediately to [`AudioState::Muted`] when muted (including
    /// sessions that started muted or were muted while probing), or
    /// [`AudioState::Pending`] while awaiting `Begin`. Returns any wire bytes
    /// needed to reconcile a mute toggle that occurred while probing.
    pub(super) fn confirm_negotiated(&mut self) -> Vec<u8> {
        if !self.should_probe() {
            return Vec::new();
        }
        self.negotiated = true;
        let mut out = Vec::new();
        if !self.format_sent {
            out.extend_from_slice(&encode_set_format(self.format));
            self.format_sent = true;
        }
        if self.muted && self.stream_enabled {
            out.extend_from_slice(&encode_disable());
            self.stream_enabled = false;
        } else if !self.muted && !self.stream_enabled {
            out.extend_from_slice(&encode_enable());
            self.stream_enabled = true;
        }
        if self.device_failed.is_none() {
            let next = if self.muted {
                AudioState::Muted
            } else if self.saw_audio_stream || self.player.is_some() {
                AudioState::Playing
            } else {
                AudioState::Pending
            };
            self.set_state(next);
        }
        out
    }

    /// Handles one parsed server QEMU Audio message (`Begin`, `End`, or `Data`).
    pub(super) fn on_event(&mut self, event: QemuAudioEvent) -> Vec<u8> {
        if !self.should_probe() {
            return Vec::new();
        }
        let out = if !self.negotiated {
            self.confirm_negotiated()
        } else {
            Vec::new()
        };

        match event {
            QemuAudioEvent::Begin => {
                self.saw_audio_stream = true;
                if self.ensure_player() {
                    self.set_state(if self.muted {
                        AudioState::Muted
                    } else {
                        AudioState::Playing
                    });
                }
            }
            QemuAudioEvent::Data(pcm) => {
                self.saw_audio_stream = true;
                if self.ensure_player() {
                    self.set_state(if self.muted {
                        AudioState::Muted
                    } else {
                        AudioState::Playing
                    });
                    if let Some(player) = &self.player
                        && let Err(reason) = player.push_pcm(&pcm)
                    {
                        self.close_player();
                        self.device_failed = Some(reason.clone());
                        self.set_state(AudioState::DeviceUnavailable(reason));
                    }
                }
            }
            QemuAudioEvent::End => {
                // QEMU sends End immediately after the last Data packet with no
                // client confirmation handshake, so let already-queued PCM finish
                // draining naturally instead of discarding the clip's tail.
            }
        }
        out
    }

    /// Toggles mute immediately and returns `Disable` / `Enable` wire bytes when
    /// QEMU audio has been confirmed with the server.
    pub(super) fn set_muted(&mut self, muted: bool) -> Vec<u8> {
        self.muted = muted;
        if let Some(player) = &self.player {
            player.set_muted(muted);
        }
        if !self.should_probe() {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.negotiated && self.format_sent {
            if muted && self.stream_enabled {
                out.extend_from_slice(&encode_disable());
                self.stream_enabled = false;
            } else if !muted && !self.stream_enabled {
                out.extend_from_slice(&encode_enable());
                self.stream_enabled = true;
            }
        }
        if self.device_failed.is_none() && self.negotiated {
            let next = if muted {
                AudioState::Muted
            } else if self.saw_audio_stream || self.player.is_some() {
                AudioState::Playing
            } else {
                AudioState::Pending
            };
            self.set_state(next);
        }
        out
    }

    /// Stops playback, joins the playback thread, and returns a best-effort
    /// `Disable` wire message if the server stream was enabled.
    pub(super) fn shutdown(&mut self) -> Vec<u8> {
        self.close_player();
        if self.negotiated && self.stream_enabled {
            self.stream_enabled = false;
            return encode_disable().to_vec();
        }
        Vec::new()
    }

    fn close_player(&mut self) {
        if let Some(mut player) = self.player.take() {
            player.stop();
        }
    }

    fn ensure_player(&mut self) -> bool {
        if self.device_failed.is_some() {
            return false;
        }
        if self.player.is_some() {
            return true;
        }
        match AudioPlayer::start(self.format, Arc::clone(&self.sink_factory), self.muted) {
            Ok(player) => {
                self.player = Some(player);
                true
            }
            Err(reason) => {
                self.device_failed = Some(reason.clone());
                self.set_state(AudioState::DeviceUnavailable(reason));
                false
            }
        }
    }

    fn set_state(&mut self, state: AudioState) {
        if self.state != state {
            self.state = state.clone();
            (self.emit)(Event::AudioState(state));
        }
    }
}

impl Drop for VncAudio {
    fn drop(&mut self) {
        self.close_player();
    }
}
