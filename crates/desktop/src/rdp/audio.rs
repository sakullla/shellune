//! The RDPSND static virtual channel ([MS-RDPEA]): audio playback over RDP.
//!
//! Negotiates standard `WAVE_FORMAT_PCM` (`0x0001`), replies with Client Formats
//! and QualityMode (when server version >= 6), answers Training PDUs, plays both
//! `SNDC_WAVE` (+ continuation Wave PDU) and `SNDC_WAVE2` frames through the
//! bounded [`AudioPlayer`], sends `SNDC_WAVECONFIRM` for flow control, and cleans
//! up on `SNDC_CLOSE` or session teardown.

use super::mcs::Channels;
use super::wire::{Packet, invalid};
use crate::Event;
use crate::audio::{AudioFormat, AudioPlayer, AudioSinkFactory, AudioState};
use std::io::{self, Write};
use std::sync::Arc;

pub(super) const SNDC_CLOSE: u8 = 0x01;
pub(super) const SNDC_WAVE: u8 = 0x02;
pub(super) const SNDC_SETVOLUME: u8 = 0x03;
pub(super) const SNDC_SETPITCH: u8 = 0x04;
pub(super) const SNDC_WAVECONFIRM: u8 = 0x05;
pub(super) const SNDC_TRAINING: u8 = 0x06;
pub(super) const SNDC_FORMATS: u8 = 0x07;
pub(super) const SNDC_QUALITYMODE: u8 = 0x0C;
pub(super) const SNDC_WAVE2: u8 = 0x0D;

const WAVE_FORMAT_PCM: u16 = 0x0001;
const TSSNDCAPS_ALIVE: u32 = 0x0000_0001;
const QUALITY_MODE_DYNAMIC: u16 = 0x0000;
const CLIENT_MAX_VERSION: u16 = 6;
/// Upper bound on a single reassembled RDPSND SVC PDU (4 MiB).
const MAX_RDPSND_PDU_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
struct PendingWave {
    timestamp: u16,
    format_no: u16,
    block_no: u8,
    prefix: [u8; 4],
    total_pcm_len: usize,
}

pub(super) struct RdpAudio {
    enabled: bool,
    muted: bool,
    emit: super::Emit,
    sink_factory: Arc<dyn AudioSinkFactory>,
    incoming: Vec<u8>,
    expected: Option<usize>,
    /// Negotiated PCM formats, indexed by client format number (`wFormatNo`).
    formats: Vec<AudioFormat>,
    pending_wave: Option<PendingWave>,
    player: Option<AudioPlayer>,
    state: AudioState,
    /// Set when local device open/write fails so subsequent frames degrade silently
    /// without repeatedly attempting to reopen on every packet.
    device_failed: Option<String>,
}

impl RdpAudio {
    pub(super) fn new(
        enabled: bool,
        muted: bool,
        emit: super::Emit,
        sink_factory: Arc<dyn AudioSinkFactory>,
    ) -> Self {
        Self {
            enabled,
            muted,
            emit,
            sink_factory,
            incoming: Vec::new(),
            expected: None,
            formats: Vec::new(),
            pending_wave: None,
            player: None,
            state: AudioState::Disabled,
            device_failed: None,
        }
    }

    /// Publishes the initial audio state once MCS channel assignment is known.
    pub(super) fn on_connected(&mut self, channel_assigned: bool) {
        if !self.enabled {
            return;
        }
        if channel_assigned {
            self.set_state(AudioState::Pending);
        } else {
            self.set_state(AudioState::UnsupportedByServer);
        }
    }

    /// Toggles local mute immediately without disrupting RDP flow control.
    pub(super) fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if let Some(player) = &self.player {
            player.set_muted(muted);
        }
        if !self.enabled {
            return;
        }
        match self.state {
            AudioState::Playing | AudioState::Muted => {
                self.set_state(if muted {
                    AudioState::Muted
                } else {
                    AudioState::Playing
                });
            }
            _ => {}
        }
    }

    /// Stops playback and joins the playback thread synchronously.
    pub(super) fn close(&mut self) {
        self.pending_wave = None;
        if let Some(mut player) = self.player.take() {
            player.stop();
        }
    }

    /// Receives one raw MCS static virtual channel chunk for `rdpsnd`.
    pub(super) fn receive(
        &mut self,
        ch: &Channels,
        channel_id: u16,
        out: &mut impl Write,
        body: &[u8],
    ) -> io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        match self.chunk(ch, channel_id, out, body) {
            // A malformed audio packet must never disconnect the desktop session.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                self.expected = None;
                self.incoming.clear();
                self.pending_wave = None;
                Ok(())
            }
            result => result,
        }
    }

    fn chunk(
        &mut self,
        ch: &Channels,
        channel_id: u16,
        out: &mut impl Write,
        body: &[u8],
    ) -> io::Result<()> {
        let mut p = Packet(body);
        let total = p.le32()? as usize;
        let flags = p.le32()?;
        if flags & 1 != 0 {
            self.incoming.clear();
            if total > MAX_RDPSND_PDU_BYTES {
                self.expected = None;
                self.pending_wave = None;
                return Ok(());
            }
            self.expected = Some(total);
        }
        if self.expected != Some(total) {
            return Ok(());
        }
        if self.incoming.len() + p.0.len() > total {
            return Err(invalid("invalid rdpsnd chunk length"));
        }
        self.incoming.extend_from_slice(p.0);
        if flags & 2 != 0 {
            self.expected = None;
            let message = std::mem::take(&mut self.incoming);
            if message.len() != total {
                return Err(invalid("incomplete rdpsnd message"));
            }
            self.on_pdu(ch, channel_id, out, &message)?;
        }
        Ok(())
    }

    fn on_pdu(
        &mut self,
        ch: &Channels,
        channel_id: u16,
        out: &mut impl Write,
        pdu: &[u8],
    ) -> io::Result<()> {
        // Immediately after an SNDC_WAVE (WaveInfo) PDU, the next SVC PDU is the
        // raw Wave continuation PDU (4 padding bytes followed by remaining PCM).
        if let Some(pending) = self.pending_wave.take() {
            let mut pcm = Vec::with_capacity(pending.total_pcm_len.max(4));
            let prefix_len = pending.total_pcm_len.min(4);
            pcm.extend_from_slice(&pending.prefix[..prefix_len]);
            if pdu.len() > 4 && pending.total_pcm_len > 4 {
                let want_tail = pending.total_pcm_len - 4;
                let tail = &pdu[4..];
                let take = tail.len().min(want_tail);
                pcm.extend_from_slice(&tail[..take]);
            }
            self.play_pcm(pending.format_no, &pcm);
            self.send_wave_confirm(ch, out, channel_id, pending.timestamp, pending.block_no)?;
            return Ok(());
        }

        let mut p = Packet(pdu);
        let msg_type = p.u8()?;
        let _pad = p.u8()?;
        let body_size = usize::from(p.le16()?);

        match msg_type {
            SNDC_FORMATS => {
                let body = p.take(body_size.min(p.0.len()))?;
                self.handle_formats(ch, out, channel_id, body)?;
            }
            SNDC_TRAINING => {
                let body = p.take(body_size.min(p.0.len()))?;
                self.handle_training(ch, out, channel_id, body)?;
            }
            SNDC_WAVE => {
                // WaveInfo body is always 12 bytes inside this PDU; `body_size` is
                // `8 + total_pcm_len` covering both WaveInfo.Data[0..4] and the
                // continuation Wave PDU.
                let mut info = Packet(p.take(12)?);
                let timestamp = info.le16()?;
                let format_no = info.le16()?;
                let block_no = info.u8()?;
                info.take(3)?; // bPad
                let prefix: [u8; 4] = info.take(4)?.try_into().unwrap();
                let total_pcm_len = body_size.saturating_sub(8);
                self.pending_wave = Some(PendingWave {
                    timestamp,
                    format_no,
                    block_no,
                    prefix,
                    total_pcm_len,
                });
            }
            SNDC_WAVE2 => {
                let body = p.take(body_size.min(p.0.len()))?;
                let mut w = Packet(body);
                let timestamp = w.le16()?;
                let format_no = w.le16()?;
                let block_no = w.u8()?;
                w.take(3)?; // bPad
                let _audio_timestamp = w.le32()?;
                let pcm = w.0;
                self.play_pcm(format_no, pcm);
                self.send_wave_confirm(ch, out, channel_id, timestamp, block_no)?;
            }
            SNDC_CLOSE => {
                self.close();
            }
            SNDC_SETVOLUME | SNDC_SETPITCH => {}
            _ => {}
        }
        Ok(())
    }

    fn handle_formats(
        &mut self,
        ch: &Channels,
        out: &mut impl Write,
        channel_id: u16,
        body: &[u8],
    ) -> io::Result<()> {
        let mut p = Packet(body);
        let _flags = p.le32()?;
        let _volume = p.le32()?;
        let _pitch = p.le32()?;
        let _dgram_port = p.le16()?;
        let num_formats = usize::from(p.le16()?);
        let _last_block = p.u8()?;
        let server_version = p.le16()?;
        let _pad = p.u8()?;

        let mut accepted = Vec::new();
        for _ in 0..num_formats {
            if p.0.len() < 18 {
                break;
            }
            let tag = p.le16()?;
            let channels = p.le16()?;
            let sample_rate = p.le32()?;
            let _avg_bytes = p.le32()?;
            let _block_align = p.le16()?;
            let bits_per_sample = p.le16()?;
            let cb_size = usize::from(p.le16()?);
            if p.0.len() < cb_size {
                break;
            }
            p.take(cb_size)?;

            if tag == WAVE_FORMAT_PCM {
                let fmt = AudioFormat {
                    sample_rate,
                    channels,
                    bits_per_sample,
                };
                if fmt.is_valid() && !accepted.contains(&fmt) {
                    accepted.push(fmt);
                }
            }
        }

        // Prefer 16-bit stereo 48 kHz / 44.1 kHz, then other valid PCM formats.
        accepted.sort_by_key(|f| std::cmp::Reverse(format_rank(*f)));
        self.formats = accepted;
        self.pending_wave = None;
        self.device_failed = None;

        // Reply with Client Audio Formats and Version PDU.
        let reply_version = server_version.min(CLIENT_MAX_VERSION);
        let mut reply = Vec::with_capacity(20 + self.formats.len() * 18);
        reply.extend_from_slice(&TSSNDCAPS_ALIVE.to_le_bytes());
        reply.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // volume
        reply.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // pitch 1.0
        reply.extend_from_slice(&0u16.to_le_bytes()); // wDGramPort (SVC only)
        reply.extend_from_slice(&(self.formats.len() as u16).to_le_bytes());
        reply.push(0); // cLastBlockConfirmed
        reply.extend_from_slice(&reply_version.to_le_bytes());
        reply.push(0); // bPad
        for fmt in &self.formats {
            let block_align = fmt.bytes_per_frame() as u16;
            let avg_bytes = fmt.bytes_per_second() as u32;
            reply.extend_from_slice(&WAVE_FORMAT_PCM.to_le_bytes());
            reply.extend_from_slice(&fmt.channels.to_le_bytes());
            reply.extend_from_slice(&fmt.sample_rate.to_le_bytes());
            reply.extend_from_slice(&avg_bytes.to_le_bytes());
            reply.extend_from_slice(&block_align.to_le_bytes());
            reply.extend_from_slice(&fmt.bits_per_sample.to_le_bytes());
            reply.extend_from_slice(&0u16.to_le_bytes()); // cbSize = 0
        }
        self.send_pdu(ch, out, channel_id, SNDC_FORMATS, &reply)?;

        // Per [MS-RDPEA] 2.2.2.3, QualityMode MUST follow Client Formats for version >= 6.
        if server_version >= 6 {
            let mut quality = Vec::with_capacity(4);
            quality.extend_from_slice(&QUALITY_MODE_DYNAMIC.to_le_bytes());
            quality.extend_from_slice(&0u16.to_le_bytes());
            self.send_pdu(ch, out, channel_id, SNDC_QUALITYMODE, &quality)?;
        }

        if let Some(&preferred) = self.formats.first() {
            self.ensure_player(preferred);
        } else {
            self.close();
            self.set_state(AudioState::UnsupportedByServer);
        }
        Ok(())
    }

    fn handle_training(
        &mut self,
        ch: &Channels,
        out: &mut impl Write,
        channel_id: u16,
        body: &[u8],
    ) -> io::Result<()> {
        let mut p = Packet(body);
        let timestamp = p.le16()?;
        let pack_size = p.le16()?;
        let mut reply = [0u8; 4];
        reply[..2].copy_from_slice(&timestamp.to_le_bytes());
        reply[2..4].copy_from_slice(&pack_size.to_le_bytes());
        self.send_pdu(ch, out, channel_id, SNDC_TRAINING, &reply)
    }

    fn send_wave_confirm(
        &self,
        ch: &Channels,
        out: &mut impl Write,
        channel_id: u16,
        timestamp: u16,
        block_no: u8,
    ) -> io::Result<()> {
        let mut body = [0u8; 4];
        body[..2].copy_from_slice(&timestamp.to_le_bytes());
        body[2] = block_no;
        body[3] = 0;
        self.send_pdu(ch, out, channel_id, SNDC_WAVECONFIRM, &body)
    }

    fn send_pdu(
        &self,
        ch: &Channels,
        out: &mut impl Write,
        channel_id: u16,
        msg_type: u8,
        body: &[u8],
    ) -> io::Result<()> {
        let size = u16::try_from(body.len()).map_err(|_| invalid("rdpsnd PDU too large"))?;
        let mut header = [0u8; 4];
        header[0] = msg_type;
        header[1] = 0;
        header[2..4].copy_from_slice(&size.to_le_bytes());
        ch.send_channel(out, channel_id, &header, body)
    }

    fn ensure_player(&mut self, format: AudioFormat) -> bool {
        if self.device_failed.is_some() {
            return false;
        }
        if let Some(player) = &self.player {
            if player.format() == format {
                return true;
            }
            self.close();
        }
        match AudioPlayer::start(format, Arc::clone(&self.sink_factory), self.muted) {
            Ok(player) => {
                self.player = Some(player);
                self.set_state(if self.muted {
                    AudioState::Muted
                } else {
                    AudioState::Playing
                });
                true
            }
            Err(reason) => {
                self.device_failed = Some(reason.clone());
                self.set_state(AudioState::DeviceUnavailable(reason));
                false
            }
        }
    }

    fn play_pcm(&mut self, format_no: u16, pcm: &[u8]) {
        let Some(&format) = self.formats.get(usize::from(format_no)) else {
            return;
        };
        if !self.ensure_player(format) {
            return;
        }
        if let Some(player) = &self.player
            && let Err(reason) = player.push_pcm(pcm)
        {
            self.close();
            self.device_failed = Some(reason.clone());
            self.set_state(AudioState::DeviceUnavailable(reason));
        }
    }

    fn set_state(&mut self, state: AudioState) {
        if self.state != state {
            self.state = state.clone();
            (self.emit)(Event::AudioState(state));
        }
    }
}

impl Drop for RdpAudio {
    fn drop(&mut self) {
        self.close();
    }
}

fn format_rank(fmt: AudioFormat) -> (u8, u8, u8, u32) {
    let bits_rank = if fmt.bits_per_sample == 16 { 2 } else { 1 };
    let chan_rank = if fmt.channels == 2 { 2 } else { 1 };
    let rate_rank = match fmt.sample_rate {
        48_000 => 3,
        44_100 => 2,
        _ => 1,
    };
    (bits_rank, chan_rank, rate_rank, fmt.sample_rate)
}

/// Interactive harness driving the real `RdpAudio` channel state machine without a
/// live RDP server. Tests feed scripted RDPSND PDUs step-by-step, wait on injected
/// [`AudioSink`] observations, toggle mute, and verify exact client wire replies.
pub struct RdpAudioProbe {
    channels: Channels,
    audio: RdpAudio,
    events: Arc<std::sync::Mutex<Vec<Event>>>,
    wire: Vec<u8>,
}

impl RdpAudioProbe {
    const CHANNEL_ID: u16 = 1006;

    pub fn new(sink_factory: Arc<dyn AudioSinkFactory>) -> Self {
        let channels = Channels {
            user: 1004,
            global: 1003,
            clipboard: None,
            drive: None,
            dynamic: None,
        };
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&events);
        let emit: super::Emit = Arc::new(move |event| {
            record.lock().unwrap().push(event);
        });
        let mut audio = RdpAudio::new(true, false, emit, sink_factory);
        audio.on_connected(true);
        Self {
            channels,
            audio,
            events,
            wire: Vec::new(),
        }
    }

    /// Feeds one complete server RDPSND payload (automatically wrapped in an 8-byte
    /// static virtual channel header with `FIRST | LAST`).
    pub fn feed_server_pdu(&mut self, payload: &[u8]) {
        let mut svc = Vec::with_capacity(8 + payload.len());
        svc.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        svc.extend_from_slice(&3u32.to_le_bytes()); // FIRST | LAST
        svc.extend_from_slice(payload);
        self.audio
            .receive(&self.channels, Self::CHANNEL_ID, &mut self.wire, &svc)
            .expect("rdpsnd receive");
    }

    /// Feeds one server RDPSND payload split across `chunk_size`-byte SVC fragments.
    pub fn feed_server_pdu_chunked(&mut self, payload: &[u8], chunk_size: usize) {
        let chunk_size = chunk_size.max(1);
        let total = payload.len() as u32;
        let chunks: Vec<&[u8]> = if payload.is_empty() {
            vec![&[]]
        } else {
            payload.chunks(chunk_size).collect()
        };
        for (i, part) in chunks.iter().enumerate() {
            let mut flags = 0u32;
            if i == 0 {
                flags |= 1;
            }
            if i + 1 == chunks.len() {
                flags |= 2;
            }
            let mut svc = Vec::with_capacity(8 + part.len());
            svc.extend_from_slice(&total.to_le_bytes());
            svc.extend_from_slice(&flags.to_le_bytes());
            svc.extend_from_slice(part);
            self.audio
                .receive(&self.channels, Self::CHANNEL_ID, &mut self.wire, &svc)
                .expect("rdpsnd receive chunk");
        }
    }

    /// Toggles local audio mute just as the session toolbar command does.
    pub fn set_muted(&mut self, muted: bool) {
        self.audio.set_muted(muted);
    }

    /// Returns all client RDPSND payloads sent since the last drain.
    pub fn drain_replies(&mut self) -> Vec<Vec<u8>> {
        let raw = std::mem::take(&mut self.wire);
        decode_client_rdpsnd_pdus(&raw, Self::CHANNEL_ID)
    }

    /// Returns all `Event` values emitted since the last drain.
    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    /// Closes the channel and synchronously joins any active playback thread.
    pub fn finish(mut self) {
        self.audio.close();
    }
}

/// Unwraps TPKT + X.224 + MCS SendDataRequest + SVC chunks from `wire` into
/// complete client RDPSND payloads.
fn decode_client_rdpsnd_pdus(mut wire: &[u8], expected_channel: u16) -> Vec<Vec<u8>> {
    let mut pdus = Vec::new();
    let mut current = Vec::new();
    while !wire.is_empty() {
        let Ok(data) = super::wire::read_data(&mut wire) else {
            break;
        };
        let mut p = Packet(&data);
        if p.u8().ok() != Some(0x64) {
            continue;
        }
        let _ = p.take(2); // initiator
        let Ok(ch) = p.be16() else { break };
        if ch != expected_channel {
            continue;
        }
        let _ = p.u8(); // priority/flags
        let Ok(len) = p.per_length() else { break };
        let Ok(svc_chunk) = p.take(len) else { break };
        let mut svc = Packet(svc_chunk);
        let Ok(_total) = svc.le32() else { break };
        let Ok(flags) = svc.le32() else { break };
        if flags & 1 != 0 {
            current.clear();
        }
        current.extend_from_slice(svc.0);
        if flags & 2 != 0 {
            pdus.push(std::mem::take(&mut current));
        }
    }
    pdus
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{FailingAudioSinkFactory, MemoryAudioSinkFactory};
    use std::time::{Duration, Instant};

    fn server_formats_pdu(version: u16, formats: &[(u16, u16, u32, u16)]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0u32.to_le_bytes()); // flags
        body.extend_from_slice(&0u32.to_le_bytes()); // volume
        body.extend_from_slice(&0u32.to_le_bytes()); // pitch
        body.extend_from_slice(&0u16.to_le_bytes()); // dgram port
        body.extend_from_slice(&(formats.len() as u16).to_le_bytes());
        body.push(0); // last block
        body.extend_from_slice(&version.to_le_bytes());
        body.push(0); // pad
        for &(tag, channels, rate, bits) in formats {
            let block_align = channels * (bits / 8);
            let avg = rate * u32::from(block_align);
            body.extend_from_slice(&tag.to_le_bytes());
            body.extend_from_slice(&channels.to_le_bytes());
            body.extend_from_slice(&rate.to_le_bytes());
            body.extend_from_slice(&avg.to_le_bytes());
            body.extend_from_slice(&block_align.to_le_bytes());
            body.extend_from_slice(&bits.to_le_bytes());
            body.extend_from_slice(&0u16.to_le_bytes()); // cbSize
        }
        let mut pdu = vec![SNDC_FORMATS, 0];
        pdu.extend_from_slice(&(body.len() as u16).to_le_bytes());
        pdu.extend_from_slice(&body);
        pdu
    }

    #[test]
    fn rdpsnd_negotiates_pcm_handles_training_wave_wave2_and_close() {
        let (factory, state) = MemoryAudioSinkFactory::new();
        let mut probe = RdpAudioProbe::new(Arc::new(factory));

        // Server offers unsupported ADPCM (tag 2), 44.1k stereo PCM, and 48k stereo PCM.
        let formats = server_formats_pdu(
            6,
            &[
                (0x0002, 2, 44_100, 16),
                (0x0001, 2, 44_100, 16),
                (0x0001, 2, 48_000, 16),
            ],
        );
        probe.feed_server_pdu(&formats);
        let replies = probe.drain_replies();
        assert_eq!(replies.len(), 2, "formats + quality mode");
        assert_eq!(replies[0][0], SNDC_FORMATS);
        let client_count = u16::from_le_bytes([replies[0][18], replies[0][19]]);
        assert_eq!(client_count, 2);
        let first_rate = u32::from_le_bytes(replies[0][28..32].try_into().unwrap());
        assert_eq!(first_rate, 48_000);
        assert_eq!(replies[1][0], SNDC_QUALITYMODE);

        let mut training = vec![SNDC_TRAINING, 0, 8, 0];
        training.extend_from_slice(&0x1234u16.to_le_bytes());
        training.extend_from_slice(&4u16.to_le_bytes());
        training.extend_from_slice(&[0u8; 4]);
        probe.feed_server_pdu(&training);
        assert_eq!(
            probe.drain_replies(),
            vec![vec![SNDC_TRAINING, 0, 4, 0, 0x34, 0x12, 4, 0]]
        );

        // SNDC_WAVE (WaveInfo + Wave continuation) with 8 PCM bytes on format 0 (48 kHz).
        let pcm1 = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut wave_info = vec![SNDC_WAVE, 0];
        wave_info.extend_from_slice(&((8 + pcm1.len()) as u16).to_le_bytes());
        wave_info.extend_from_slice(&0x00A1u16.to_le_bytes()); // timestamp
        wave_info.extend_from_slice(&0u16.to_le_bytes()); // format 0 (48kHz stereo)
        wave_info.push(7); // cBlockNo
        wave_info.extend_from_slice(&[0; 3]);
        wave_info.extend_from_slice(&pcm1[..4]);

        let mut wave_data = vec![0u8; 4]; // 4 padding bytes
        wave_data.extend_from_slice(&pcm1[4..]);

        probe.feed_server_pdu(&wave_info);
        probe.feed_server_pdu_chunked(&wave_data, 3);
        assert_eq!(
            probe.drain_replies(),
            vec![vec![SNDC_WAVECONFIRM, 0, 4, 0, 0xA1, 0x00, 7, 0]]
        );

        // SNDC_WAVE2 with 8 PCM bytes on format 0.
        let pcm2 = [9u8, 10, 11, 12, 13, 14, 15, 16];
        let mut wave2 = vec![SNDC_WAVE2, 0];
        wave2.extend_from_slice(&((12 + pcm2.len()) as u16).to_le_bytes());
        wave2.extend_from_slice(&0x00B2u16.to_le_bytes()); // timestamp
        wave2.extend_from_slice(&0u16.to_le_bytes()); // format 0
        wave2.push(8); // cBlockNo
        wave2.extend_from_slice(&[0; 3]);
        wave2.extend_from_slice(&1000u32.to_le_bytes()); // dwAudioTimeStamp
        wave2.extend_from_slice(&pcm2);

        probe.feed_server_pdu(&wave2);
        assert_eq!(
            probe.drain_replies(),
            vec![vec![SNDC_WAVECONFIRM, 0, 4, 0, 0xB2, 0x00, 8, 0]]
        );

        // Wait for the playback thread to drain both PCM blocks before closing.
        let expected: Vec<u8> = [pcm1.as_slice(), pcm2.as_slice()].concat();
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.lock().unwrap().written_bytes.len() < expected.len() {
            assert!(Instant::now() < deadline, "PCM bytes were not played");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state.lock().unwrap().written_bytes, expected);

        let close = vec![SNDC_CLOSE, 0, 0, 0];
        probe.feed_server_pdu(&close);
        assert_eq!(
            state.lock().unwrap().dropped_sinks,
            1,
            "SNDC_CLOSE released the player"
        );

        let events = probe.drain_events();
        assert!(events.contains(&Event::AudioState(AudioState::Pending)));
        assert!(events.contains(&Event::AudioState(AudioState::Playing)));
        probe.finish();
    }

    #[test]
    fn rdpsnd_degrades_to_device_unavailable_without_stalling_wave_confirm() {
        let failing = Arc::new(FailingAudioSinkFactory::new("no local speakers"));
        let mut probe = RdpAudioProbe::new(failing);
        let formats = server_formats_pdu(6, &[(0x0001, 2, 44_100, 16)]);
        let mut wave2 = vec![SNDC_WAVE2, 0, 16, 0];
        wave2.extend_from_slice(&0x0055u16.to_le_bytes());
        wave2.extend_from_slice(&0u16.to_le_bytes());
        wave2.push(3);
        wave2.extend_from_slice(&[0; 3]);
        wave2.extend_from_slice(&0u32.to_le_bytes());
        wave2.extend_from_slice(&[1, 2, 3, 4]);

        probe.feed_server_pdu(&formats);
        probe.feed_server_pdu(&wave2);
        let events = probe.drain_events();
        let replies = probe.drain_replies();
        assert!(
            events.contains(&Event::AudioState(AudioState::DeviceUnavailable(
                "no local speakers".to_owned()
            )))
        );
        assert!(
            replies
                .iter()
                .any(|pdu| pdu == &[SNDC_WAVECONFIRM, 0, 4, 0, 0x55, 0x00, 3, 0]),
            "WaveConfirm must still be sent when local audio is unavailable: {replies:?}"
        );
        probe.finish();
    }

    #[test]
    fn rdpsnd_reports_unsupported_when_server_offers_no_pcm_formats() {
        let (factory, _state) = MemoryAudioSinkFactory::new();
        let mut probe = RdpAudioProbe::new(Arc::new(factory));
        let formats = server_formats_pdu(6, &[(0x0002, 2, 44_100, 16)]);
        probe.feed_server_pdu(&formats);
        let events = probe.drain_events();
        let replies = probe.drain_replies();
        assert!(events.contains(&Event::AudioState(AudioState::UnsupportedByServer)));
        assert_eq!(replies[0][0], SNDC_FORMATS);
        let client_count = u16::from_le_bytes([replies[0][18], replies[0][19]]);
        assert_eq!(client_count, 0);
        probe.finish();
    }
}
