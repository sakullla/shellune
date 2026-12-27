//! Incremental RFB decoder. Pixel updates can span arbitrarily many socket reads.
use crate::MAX_FRAME_BYTES;
use std::io::{self, Read};

/// Reads exactly one buffer, so every protocol step either has its bytes or fails
/// with the error the transport reported.
pub(crate) fn read_exact(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<()> {
    reader.read_exact(buffer)
}

/// One rectangle of a framebuffer update, as far as this client decodes it.
pub(crate) enum Rect {
    Raw {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        pixels: Vec<u8>,
    },
    Copy {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        source_x: u16,
        source_y: u16,
    },
    Resize {
        width: u16,
        height: u16,
    },
}

/// What the server sent.
pub(crate) enum Message {
    Rectangle(Rect),
    Pointer(crate::PointerShape),
    Layout {
        width: u16,
        height: u16,
        reason: u16,
        result: u16,
        screen: Option<(u32, u32)>,
    },
    UpdateEnd,
    EndContinuous,
    Fence {
        flags: u32,
        payload: Vec<u8>,
    },
    Bell,
    /// Classic cut text: ISO 8859-1 bytes.
    CutText(Vec<u8>),
    /// Extended clipboard payload: the flags word and what the action carries.
    ExtendedCutText(Vec<u8>),
    /// Server acknowledged QEMU Audio pseudo-encoding (-259).
    QemuAudioAck,
    /// QEMU Audio server message (RFB type 255, subtype 1).
    QemuAudio(super::audio::QemuAudioEvent),
    /// A valid message this client has no use for (a colour map under true colour).
    Ignored,
}

/// Encodings this client requests and decodes. Anything else is a protocol error
/// here rather than a silently wrong picture.
const RAW: i32 = 0;
const COPY_RECT: i32 = 1;
const HEXTILE: i32 = 5;
const DESKTOP_SIZE: i32 = -223;
const LAST_RECT: i32 = -224;
pub(super) const RICH_CURSOR: i32 = -239;

/// Hextile sub-encoding bits.
const HEXTILE_RAW: u8 = 1;
const HEXTILE_BACKGROUND: u8 = 2;
const HEXTILE_FOREGROUND: u8 = 4;
const HEXTILE_SUBRECTS: u8 = 8;
const HEXTILE_COLOURED: u8 = 16;

/// Four bytes per pixel: the format this client pins before any update is asked
/// for, so every encoding carries pixels in it.
const BYTES_PER_PIXEL: usize = 4;

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Cursor<'a> {
        Cursor { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let slice = self.data.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
}

enum Parsed {
    /// Not enough bytes yet: nothing was consumed.
    Incomplete,
    Complete(Message, usize),
}

/// A pixel rectangle is published in bands. A slow full-screen update can
/// therefore paint before its last byte arrives, with bounded scratch storage.
const BAND_ROWS: usize = 64;

struct PixelRectangle {
    x: u16,
    y: u16,
    width: usize,
    height: usize,
    row: usize,
    raw_column: usize,
    hextile: Option<Tiles>,
    startup: bool,
}

#[derive(Default)]
struct Tiles {
    x: usize,
    y: usize,
    background: [u8; 4],
    foreground: [u8; 4],
    band: Vec<u8>,
    published_x: usize,
}

impl PixelRectangle {
    fn next_band(&mut self, cursor: &mut Cursor<'_>) -> Result<Option<Rect>, String> {
        let max_rows = (self.height - self.row).min(BAND_ROWS);
        let row_bytes = self.width * BYTES_PER_PIXEL;
        let rows = if self.hextile.is_none() {
            let available = (cursor.data.len() - cursor.at) / BYTES_PER_PIXEL;
            if self.raw_column != 0 || available < self.width {
                // A wide scanline can itself take seconds on a narrow link.
                // Deliver spans of at least 1 KiB unless the row ends sooner.
                let left = self.width - self.raw_column;
                let span = left.min(available);
                if span < left.min(256) {
                    return Ok(None);
                }
                let x = self.x + self.raw_column as u16;
                let y = self.y + self.row as u16;
                let pixels = cursor.take(span * BYTES_PER_PIXEL).unwrap().to_vec();
                self.raw_column += span;
                if self.raw_column == self.width {
                    self.raw_column = 0;
                    self.row += 1;
                }
                return Ok(Some(Rect::Raw {
                    x,
                    y,
                    width: span as u16,
                    height: 1,
                    pixels,
                }));
            }
            max_rows.min(available / self.width)
        } else if self.startup {
            max_rows.min(16)
        } else {
            max_rows
        };
        let size = rows * row_bytes;
        let pixels = if let Some(tiles) = self.hextile.as_mut() {
            tiles.band.resize(size, 0);
            while tiles.y < rows {
                let mut tile = Cursor::new(&cursor.data[cursor.at..]);
                if !tiles.decode(&mut tile, self.width, rows)? {
                    // On a slow first screen, paint the complete tiles we already
                    // have, even when the rest of this tile row is still in flight.
                    if self.startup && tiles.x > tiles.published_x {
                        let left = tiles.published_x;
                        let end = tiles.x;
                        let pixels = tiles.span(self.width, rows, left, end);
                        tiles.published_x = end;
                        return Ok(Some(Rect::Raw {
                            x: self.x + left as u16,
                            y: self.y + self.row as u16,
                            width: (end - left) as u16,
                            height: rows as u16,
                            pixels,
                        }));
                    }
                    return Ok(None);
                }
                cursor.at += tile.at;
                tiles.x += 16;
                if tiles.x >= self.width {
                    tiles.x = 0;
                    tiles.y += 16;
                }
            }
            tiles.y = 0;
            let left = std::mem::take(&mut tiles.published_x);
            if left != 0 {
                let pixels = tiles.span(self.width, rows, left, self.width);
                let y = self.y + self.row as u16;
                self.row += rows;
                return Ok(Some(Rect::Raw {
                    x: self.x + left as u16,
                    y,
                    width: (self.width - left) as u16,
                    height: rows as u16,
                    pixels,
                }));
            }
            std::mem::take(&mut tiles.band)
        } else {
            let Some(bytes) = cursor.take(size) else {
                return Ok(None);
            };
            bytes.to_vec()
        };
        let y = self.y + self.row as u16;
        self.row += rows;
        Ok(Some(Rect::Raw {
            x: self.x,
            y,
            width: self.width as u16,
            height: rows as u16,
            pixels,
        }))
    }
}

impl Tiles {
    fn span(&self, stride: usize, rows: usize, left: usize, right: usize) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((right - left) * rows * BYTES_PER_PIXEL);
        for row in self.band.chunks_exact(stride * BYTES_PER_PIXEL).take(rows) {
            pixels.extend_from_slice(&row[left * BYTES_PER_PIXEL..right * BYTES_PER_PIXEL]);
        }
        pixels
    }

    /// Commit colours and pixels only once the complete tile is available.
    fn decode(
        &mut self,
        cursor: &mut Cursor<'_>,
        width: usize,
        rows: usize,
    ) -> Result<bool, String> {
        let tile_w = (width - self.x).min(16);
        let tile_h = (rows - self.y).min(16);
        let Some(&flags) = cursor.take(1).and_then(|s| s.first()) else {
            return Ok(false);
        };
        if flags & HEXTILE_RAW != 0 {
            let Some(raw) = cursor.take(tile_w * tile_h * 4) else {
                return Ok(false);
            };
            for (dy, row) in raw.chunks_exact(tile_w * 4).enumerate() {
                let at = ((self.y + dy) * width + self.x) * 4;
                self.band[at..at + row.len()].copy_from_slice(row);
            }
            return Ok(true);
        }
        let mut background = self.background;
        let mut foreground = self.foreground;
        for (flag, colour) in [
            (HEXTILE_BACKGROUND, &mut background),
            (HEXTILE_FOREGROUND, &mut foreground),
        ] {
            if flags & flag != 0 {
                let Some(value) = cursor.take(4) else {
                    return Ok(false);
                };
                colour.copy_from_slice(value);
            }
        }
        let coloured = flags & HEXTILE_COLOURED != 0;
        let entry = if coloured { 6 } else { 2 };
        let subrects = if flags & HEXTILE_SUBRECTS != 0 {
            let Some(count) = cursor.take(1) else {
                return Ok(false);
            };
            let Some(data) = cursor.take(usize::from(count[0]) * entry) else {
                return Ok(false);
            };
            data
        } else {
            &[]
        };
        self.background = background;
        self.foreground = foreground;
        paint(
            &mut self.band,
            width,
            self.x,
            self.y,
            tile_w,
            tile_h,
            &background,
        );
        for sub in subrects.chunks_exact(entry) {
            let (colour, geometry) = sub.split_at(entry - 2);
            let x = usize::from(geometry[0] >> 4);
            let y = usize::from(geometry[0] & 15);
            let w = usize::from(geometry[1] >> 4) + 1;
            let h = usize::from(geometry[1] & 15) + 1;
            if x + w > tile_w || y + h > tile_h {
                return Err(format!(
                    "a hextile sub-rectangle {w}x{h} at {x},{y} is outside its {tile_w}x{tile_h} tile"
                ));
            }
            paint(
                &mut self.band,
                width,
                self.x + x,
                self.y + y,
                w,
                h,
                if coloured { colour } else { &foreground },
            );
        }
        Ok(true)
    }
}

#[derive(Default)]
pub(crate) struct Incoming {
    pending: Vec<u8>,
    offset: usize,
    remaining: Option<u16>,
    pixels: Option<PixelRectangle>,
    seen_pixel_rectangle: bool,
    zrle: Option<super::zrle::Rectangle>,
    inflater: Option<flate2::Decompress>,
}

impl Incoming {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        if self.offset != 0 {
            self.pending.drain(..self.offset);
            self.offset = 0;
        }
        self.pending.extend_from_slice(bytes);
    }

    pub(crate) fn take(&mut self) -> Result<Option<Message>, String> {
        loop {
            // A large clipboard transfer should not reserve its peak buffer
            // for the rest of an idle desktop session.
            if self.offset == self.pending.len() && self.pending.capacity() > 1024 * 1024 {
                self.pending = Vec::new();
                self.offset = 0;
            }
            let data = &self.pending[self.offset..];
            let mut cursor = Cursor::new(data);
            if let Some(rect) = &mut self.zrle {
                let mut input = data;
                let z = self
                    .inflater
                    .get_or_insert_with(|| flate2::Decompress::new(true));
                let (tile, done) = rect.take(z, &mut input)?;
                self.offset += data.len() - input.len();
                if done {
                    self.zrle = None;
                    continue;
                }
                return Ok(tile.map(Message::Rectangle));
            }
            if let Some(rect) = &mut self.pixels {
                let band = rect.next_band(&mut cursor)?;
                self.offset += cursor.at;
                if rect.row == rect.height {
                    self.pixels = None;
                }
                return Ok(band.map(Message::Rectangle));
            }
            if let Some(remaining) = self.remaining {
                if remaining == 0 {
                    self.remaining = None;
                    return Ok(Some(Message::UpdateEnd));
                }
                let (Some(x), Some(y), Some(width), Some(height), Some(encoding)) = (
                    cursor.u16(),
                    cursor.u16(),
                    cursor.u16(),
                    cursor.u16(),
                    cursor.i32(),
                ) else {
                    return Ok(None);
                };
                let rect = match encoding {
                    RAW | HEXTILE | 16 => {
                        let bytes = u64::from(width) * u64::from(height) * 4;
                        if bytes == 0
                            || bytes > MAX_FRAME_BYTES as u64
                            || x.checked_add(width).is_none()
                            || y.checked_add(height).is_none()
                        {
                            return Err(format!(
                                "invalid pixel rectangle of {width}x{height} at {x},{y}"
                            ));
                        }
                        if encoding == 16 {
                            let Some(length) = cursor.i32() else {
                                return Ok(None);
                            };
                            if length <= 0 || length as usize > MAX_FRAME_BYTES * 2 {
                                return Err("invalid ZRLE compressed size".into());
                            }
                            self.zrle = Some(super::zrle::Rectangle::new(
                                x,
                                y,
                                width,
                                height,
                                length as usize,
                            ));
                        } else {
                            self.pixels = Some(PixelRectangle {
                                x,
                                y,
                                width: usize::from(width),
                                height: usize::from(height),
                                row: 0,
                                raw_column: 0,
                                hextile: (encoding == HEXTILE).then(Tiles::default),
                                startup: !self.seen_pixel_rectangle,
                            });
                        }
                        self.seen_pixel_rectangle = true;
                        None
                    }
                    COPY_RECT => {
                        let (Some(source_x), Some(source_y)) = (cursor.u16(), cursor.u16()) else {
                            return Ok(None);
                        };
                        Some(Rect::Copy {
                            x,
                            y,
                            width,
                            height,
                            source_x,
                            source_y,
                        })
                    }
                    RICH_CURSOR => {
                        // RFC 6143 7.8.1: pixel data followed by a one-bit mask,
                        // padded to a byte boundary on each row.
                        let w = usize::from(width);
                        let h = usize::from(height);
                        let shape = if w == 0 || h == 0 {
                            crate::PointerShape::Hidden
                        } else {
                            if w > 512 || h > 512 || x >= width || y >= height {
                                return Err(format!(
                                    "invalid cursor {width}x{height} at hotspot {x},{y}"
                                ));
                            }
                            let mask_stride = w.div_ceil(8);
                            let (Some(raw), Some(mask)) =
                                (cursor.take(w * h * 4), cursor.take(mask_stride * h))
                            else {
                                return Ok(None);
                            };
                            let mut pixels = raw.to_vec();
                            for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                                let col = i % w;
                                if mask[i / w * mask_stride + col / 8] & (0x80 >> (col % 8)) != 0 {
                                    pixel[3] = 255;
                                } else {
                                    pixel.fill(0);
                                }
                            }
                            crate::PointerShape::Bitmap {
                                width,
                                height,
                                hotspot: (x, y),
                                pixels: pixels.into(),
                            }
                        };
                        self.remaining = Some(remaining - 1);
                        self.offset += cursor.at;
                        return Ok(Some(Message::Pointer(shape)));
                    }
                    -308 => {
                        let Some(header) = cursor.take(4) else {
                            return Ok(None);
                        };
                        let count = usize::from(header[0]);
                        let Some(screens) = cursor.take(count * 16) else {
                            return Ok(None);
                        };
                        let screen = (count == 1).then(|| {
                            (
                                u32::from_be_bytes(screens[0..4].try_into().unwrap()),
                                u32::from_be_bytes(screens[12..16].try_into().unwrap()),
                            )
                        });
                        self.remaining = Some(remaining - 1);
                        self.offset += cursor.at;
                        return Ok(Some(Message::Layout {
                            width,
                            height,
                            reason: x,
                            result: y,
                            screen,
                        }));
                    }
                    DESKTOP_SIZE => Some(Rect::Resize { width, height }),
                    super::audio::QEMU_AUDIO => {
                        self.remaining = Some(remaining - 1);
                        self.offset += cursor.at;
                        return Ok(Some(Message::QemuAudioAck));
                    }
                    // TigerVNC/x11vnc/QEMU-without-audio may send -258 (QEMU Extended
                    // Key Event, 0-byte payload). Consume it cleanly without treating
                    // it as QEMU Audio support.
                    -258 => {
                        self.remaining = Some(remaining - 1);
                        self.offset += cursor.at;
                        return Ok(Some(Message::Ignored));
                    }
                    LAST_RECT => {
                        self.remaining = None;
                        self.offset += cursor.at;
                        return Ok(Some(Message::UpdateEnd));
                    }
                    other => {
                        return Err(format!(
                            "the server used encoding {other}, which this client did not request"
                        ));
                    }
                };
                self.remaining = Some(remaining - 1);
                self.offset += cursor.at;
                if let Some(rect) = rect {
                    return Ok(Some(Message::Rectangle(rect)));
                }
                continue;
            }
            let Some(&kind) = data.first() else {
                return Ok(None);
            };
            cursor.take(1);
            let parsed = match kind {
                0 => {
                    cursor.take(1);
                    let Some(count) = cursor.u16() else {
                        return Ok(None);
                    };
                    self.remaining = Some(count);
                    self.offset += cursor.at;
                    continue;
                }
                1 => colour_map(&mut cursor)?,
                2 => Parsed::Complete(Message::Bell, 1),
                3 => cut_text(&mut cursor)?,
                150 => Parsed::Complete(Message::EndContinuous, 1),
                248 => fence(&mut cursor)?,
                super::audio::MSG_QEMU => qemu_message(&mut cursor)?,
                other => {
                    return Err(format!(
                        "the server sent RFB message type {other}, which this client does not read"
                    ));
                }
            };
            return match parsed {
                Parsed::Incomplete => Ok(None),
                Parsed::Complete(message, used) => {
                    self.offset += used;
                    Ok(Some(message))
                }
            };
        }
    }
}

/// Fills a rectangle of the desktop buffer with one four-byte pixel.
fn paint(
    out: &mut [u8],
    desktop_width: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    pixel: &[u8],
) {
    let colour: [u8; BYTES_PER_PIXEL] = pixel.try_into().expect("four-byte wire pixel");
    for row in 0..height {
        let start = ((y + row) * desktop_width + x) * BYTES_PER_PIXEL;
        out[start..start + width * BYTES_PER_PIXEL]
            .as_chunks_mut::<BYTES_PER_PIXEL>()
            .0
            .fill(colour);
    }
}

fn colour_map(cursor: &mut Cursor<'_>) -> Result<Parsed, String> {
    // A true-colour session never uses the map, but a server may still send it.
    if cursor.take(3).is_none() {
        return Ok(Parsed::Incomplete);
    }
    let Some(count) = cursor.u16() else {
        return Ok(Parsed::Incomplete);
    };
    if cursor.take(usize::from(count) * 6).is_none() {
        return Ok(Parsed::Incomplete);
    }
    Ok(Parsed::Complete(Message::Ignored, cursor.at))
}

fn fence(cursor: &mut Cursor<'_>) -> Result<Parsed, String> {
    let (Some(_), Some(flags), Some(length)) = (cursor.take(3), cursor.i32(), cursor.take(1))
    else {
        return Ok(Parsed::Incomplete);
    };
    if length[0] > 64 {
        return Err("a fence payload exceeds 64 bytes".into());
    }
    let Some(payload) = cursor.take(usize::from(length[0])) else {
        return Ok(Parsed::Incomplete);
    };
    Ok(Parsed::Complete(
        Message::Fence {
            flags: flags as u32,
            payload: payload.to_vec(),
        },
        cursor.at,
    ))
}

fn cut_text(cursor: &mut Cursor<'_>) -> Result<Parsed, String> {
    if cursor.take(3).is_none() {
        return Ok(Parsed::Incomplete);
    }
    let Some(length) = cursor.i32() else {
        return Ok(Parsed::Incomplete);
    };
    // A negative length is the extended clipboard form; its bytes include the
    // four-byte flags word that the length covers.
    let size = length.unsigned_abs() as usize;
    if size > 1 << 24 {
        return Err("a cut text message exceeds the 16 MiB bound".to_owned());
    }
    let Some(payload) = cursor.take(size) else {
        return Ok(Parsed::Incomplete);
    };
    Ok(Parsed::Complete(
        if length < 0 {
            Message::ExtendedCutText(payload.to_vec())
        } else {
            Message::CutText(payload.to_vec())
        },
        cursor.at,
    ))
}

/// Upper bound on one QEMU Audio data payload (2 MiB).
const MAX_QEMU_AUDIO_BYTES: usize = 2 * 1024 * 1024;

fn qemu_message(cursor: &mut Cursor<'_>) -> Result<Parsed, String> {
    let Some(sub_type) = cursor.take(1).map(|b| b[0]) else {
        return Ok(Parsed::Incomplete);
    };
    if sub_type != super::audio::SUBTYPE_AUDIO {
        return Err(format!(
            "the server sent unsupported QEMU RFB submessage type {sub_type}, whose wire length is unknown"
        ));
    }
    let Some(operation) = cursor.u16() else {
        return Ok(Parsed::Incomplete);
    };
    match operation {
        super::audio::SERVER_OP_END => Ok(Parsed::Complete(
            Message::QemuAudio(super::audio::QemuAudioEvent::End),
            cursor.at,
        )),
        super::audio::SERVER_OP_BEGIN => Ok(Parsed::Complete(
            Message::QemuAudio(super::audio::QemuAudioEvent::Begin),
            cursor.at,
        )),
        super::audio::SERVER_OP_DATA => {
            let Some(length) = cursor.u32() else {
                return Ok(Parsed::Incomplete);
            };
            let size = length as usize;
            if size > MAX_QEMU_AUDIO_BYTES {
                return Err("a QEMU audio payload exceeds the 2 MiB bound".to_owned());
            }
            let Some(pcm) = cursor.take(size) else {
                return Ok(Parsed::Incomplete);
            };
            Ok(Parsed::Complete(
                Message::QemuAudio(super::audio::QemuAudioEvent::Data(pcm.to_vec())),
                cursor.at,
            ))
        }
        other => Err(format!(
            "the server sent unknown QEMU audio operation {other}, whose wire length is unknown"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hextile_message(width: u16, height: u16, body: &[u8]) -> Vec<u8> {
        let mut update = vec![0u8, 0];
        update.extend_from_slice(&1u16.to_be_bytes());
        update.extend_from_slice(&0u16.to_be_bytes());
        update.extend_from_slice(&0u16.to_be_bytes());
        update.extend_from_slice(&width.to_be_bytes());
        update.extend_from_slice(&height.to_be_bytes());
        update.extend_from_slice(&5i32.to_be_bytes());
        update.extend_from_slice(body);
        update
    }

    fn decoded_pixels(body: &[u8], width: u16, height: u16) -> Vec<u8> {
        let mut incoming = Incoming::default();
        incoming.push(&hextile_message(width, height, body));
        let Some(Message::Rectangle(rect)) = incoming.take().expect("parsed") else {
            panic!("an update");
        };
        let Rect::Raw { pixels, .. } = &rect else {
            panic!("raw pixels");
        };
        pixels.clone()
    }

    #[test]
    fn fragmented_raw_bands_and_nonzero_colour_map_stay_in_sync() {
        let mut stream = vec![1, 0, 0, 2, 0, 1, 0, 1, 0, 2, 0, 3];
        let mut update = hextile_message(1, 65, &[]);
        update[12..16].copy_from_slice(&RAW.to_be_bytes());
        stream.extend_from_slice(&update);
        let pixels: Vec<_> = (0u8..=64).flat_map(|i| [i; 4]).collect();
        stream.extend_from_slice(&pixels);
        stream.push(2); // A bell immediately follows the update.
        let mut incoming = Incoming::default();
        let mut painted = Vec::new();
        let mut events = Vec::new();
        for part in stream.chunks(3) {
            incoming.push(part);
            while let Some(message) = incoming.take().unwrap() {
                events.push(match message {
                    Message::Ignored => "map",
                    Message::Rectangle(Rect::Raw { pixels, .. }) => {
                        painted.extend(pixels);
                        "band"
                    }
                    Message::UpdateEnd => "end",
                    Message::Bell => "bell",
                    _ => panic!("unexpected event"),
                });
            }
        }
        assert_eq!(painted, pixels);
        assert_eq!(events.first(), Some(&"map"));
        assert_eq!(events[1..66], ["band"; 65]);
        assert_eq!(events[66..], ["end", "bell"]);
    }

    #[test]
    fn hextile_tiles_decode_and_a_rectangle_outside_its_tile_is_refused() {
        let raw = [1u8, 10, 11, 12, 13, 20, 21, 22, 23];
        let second_tile = {
            let mut pixels = [1, 2, 3, 4].repeat(16);
            pixels.extend([5, 6, 7, 8]);
            pixels
        };
        type Case<'a> = (&'a str, (u16, u16), &'a [u8], Vec<u8>);
        let cases: [Case; 4] = [
            (
                "background",
                (2, 1),
                &[2, 1, 2, 3, 4],
                [1, 2, 3, 4].repeat(2),
            ),
            (
                "coloured sub-rectangle",
                (2, 1),
                &[2 | 4 | 8 | 16, 1, 2, 3, 4, 5, 6, 7, 8, 1, 9, 9, 9, 9, 0, 0],
                vec![9, 9, 9, 9, 1, 2, 3, 4],
            ),
            (
                "background inherited by the second tile",
                (17, 1),
                &[2, 1, 2, 3, 4, 4 | 8, 5, 6, 7, 8, 1, 0, 0],
                second_tile,
            ),
            ("raw", (2, 1), &raw, raw[1..].to_vec()),
        ];
        for (name, (width, height), body, expected) in cases {
            assert_eq!(decoded_pixels(body, width, height), expected, "{name}");
        }
        let outside = [2 | 4 | 8, 1, 2, 3, 4, 5, 6, 7, 8, 1, 0xFE, 0x00];
        let mut incoming = Incoming::default();
        incoming.push(&hextile_message(4, 4, &outside));
        assert!(incoming.take().is_err(), "outside its tile");
    }
}
