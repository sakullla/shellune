//! The clipboard a remote desktop shares with this computer (R1-R4).
//!
//! Both directions are pure functions, so the format rules are tested without a
//! window, a server or the native libraries:
//!
//! * [local_offer] turns what this computer's clipboard holds into the entries the
//!   backend offers the remote side: text and DIB for RDP, text for VNC.
//! * [local_item] turns what the remote side copied into the one item this
//!   computer's clipboard takes: the text and the image together, a DIB decoded to
//!   PNG first because that is what this computer's clipboard carries.
//! * [prints] names the parts of a clipboard item, so the pane can tell content it
//!   already shared - or just received - from content it has not.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;

use gpui::{ClipboardItem, Image, ImageFormat};
use image::codecs::bmp::BmpDecoder;
use image::{DynamicImage, ImageDecoder, RgbaImage};

use crate::app::desktop::{ClipboardEntry, ClipboardKind};
use shellune_core::ProtocolKind;

/// The largest image entry the backend takes or delivers, in bytes.
pub const MAX_IMAGE_BYTES: usize = shellune_desktop::MAX_CLIPBOARD_IMAGE_BYTES;

/// The largest picture a clipboard image may decode to, in bytes of RGBA. A header
/// is only a few numbers; this stops one from asking for an absurd allocation.
const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;

/// `sizeof(BITMAPINFOHEADER)`.
const BITMAPINFOHEADER_SIZE: u32 = 40;
/// `BI_RGB`: uncompressed pixels with no masks.
const BI_RGB: u32 = 0;

/// What this computer's clipboard offers the remote side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalOffer {
    /// The entries to send, each kind at most once. Empty when nothing could be
    /// offered.
    pub entries: Vec<ClipboardEntry>,
    /// Whether an image was too large for the negotiated clipboard format.
    pub image_too_large: bool,
}

/// The entries this computer's clipboard offers the remote side.
///
/// Decode an image only when the peer's protocol can carry it.
#[must_use]
pub fn local_offer(item: &ClipboardItem, protocol: ProtocolKind) -> LocalOffer {
    offer_within(item, protocol, MAX_IMAGE_BYTES)
}

fn offer_within(item: &ClipboardItem, protocol: ProtocolKind, bound: usize) -> LocalOffer {
    let mut offer = LocalOffer::default();
    if let Some(text) = item.text().filter(|s| !s.is_empty()) {
        offer.entries.push(ClipboardEntry::text(&text));
    }
    if protocol != ProtocolKind::Rdp {
        return offer;
    }
    let Some(image) = item.entries().iter().find_map(|entry| match entry {
        gpui::ClipboardEntry::Image(image) => Some(image),
        _ => None,
    }) else {
        return offer;
    };
    let Some(format) = raster_format(image.format) else {
        return offer;
    };
    let Ok(decoder) =
        image::ImageReader::with_format(Cursor::new(image.bytes.as_slice()), format).into_decoder()
    else {
        return offer;
    };
    let (w, h) = decoder.dimensions();
    let size = u64::from(w)
        .saturating_mul(u64::from(h))
        .saturating_mul(4)
        .saturating_add(u64::from(BITMAPINFOHEADER_SIZE));
    if size > bound as u64 || decoder.total_bytes() > MAX_DECODED_BYTES {
        offer.image_too_large = true;
    } else if let Ok(image) = DynamicImage::from_decoder(decoder)
        && let Some(dib) = rgba_to_dib(&image.into_rgba8())
    {
        offer.entries.push(ClipboardEntry::dib(dib));
    }
    offer
}

/// The item this computer's clipboard takes for what the remote side copied, or
/// `None` when nothing in it can be pasted here.
///
/// Text and image are written together as one item, so a program here pastes
/// whichever it understands. The image is the PNG when the remote side offered one,
/// otherwise its DIB decoded to PNG; an image that does not decode is left out and
/// the text still arrives.
///
/// Line breaks are written in this computer's own style (R1): a Windows server
/// copies CRLF, which a program on macOS or Linux would paste with a stray `\r` on
/// every line, and a Linux VNC server copies LF, which older Windows programs run
/// together.
#[must_use]
pub fn local_item(entries: &[ClipboardEntry]) -> Option<ClipboardItem> {
    let mut parts = Vec::new();
    if let Some(text) = entries
        .iter()
        .find_map(ClipboardEntry::as_text)
        .filter(|text| !text.is_empty())
    {
        parts.push(gpui::ClipboardEntry::from(local_line_breaks(
            text,
            cfg!(windows),
        )));
    }
    let png = entries
        .iter()
        .find(|entry| entry.kind == ClipboardKind::Png && is_png(&entry.bytes))
        .map(|entry| entry.bytes.clone())
        .or_else(|| {
            entries
                .iter()
                .find(|entry| entry.kind == ClipboardKind::Dib)
                .and_then(|entry| dib_to_png(&entry.bytes))
        });
    if let Some(png) = png {
        parts.push(gpui::ClipboardEntry::Image(Image::from_bytes(
            ImageFormat::Png,
            png,
        )));
    }
    if parts.is_empty() {
        return None;
    }
    Some(ClipboardItem::new_entries(parts))
}

/// One number per part of a clipboard item - its text, each image - or nothing for
/// an item with neither.
///
/// Text is compared with its line breaks unified, because each side writes them its
/// own way. A platform may read back only part of what was written - a write carries
/// text, PNG and DIB, while a read returns at most one text and one image, and an
/// image may come back in another encoding - so the pane compares parts, see
/// [already_shared].
#[must_use]
pub fn prints(item: &ClipboardItem) -> Vec<u64> {
    let mut prints = Vec::new();
    if let Some(text) = item.text().filter(|text| !text.is_empty()) {
        let mut hasher = DefaultHasher::new();
        "text".hash(&mut hasher);
        text.replace("\r\n", "\n").hash(&mut hasher);
        prints.push(hasher.finish());
    }
    for entry in item.entries() {
        if let gpui::ClipboardEntry::Image(image) = entry {
            let mut hasher = DefaultHasher::new();
            "image".hash(&mut hasher);
            image.format.hash(&mut hasher);
            image.bytes.hash(&mut hasher);
            prints.push(hasher.finish());
        }
    }
    prints
}

/// The text with every line break - CRLF, a lone LF, a lone CR - written as CRLF
/// when `crlf` is set and as LF otherwise.
#[must_use]
fn local_line_breaks(text: &str, crlf: bool) -> String {
    let break_as = if crlf { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\n']) {
        out.push_str(&rest[..at]);
        out.push_str(break_as);
        let skip = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[at + skip..];
    }
    out.push_str(rest);
    out
}

/// Whether every part of `current` is among the parts last shared, so offering it
/// again would tell the remote side nothing new.
#[must_use]
pub fn already_shared(current: &[u64], shared: &[u64]) -> bool {
    !current.is_empty() && current.iter().all(|print| shared.contains(print))
}

/// Whether the bytes start like a PNG file.
fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// The picture of a clipboard image, or `None` for a format this build cannot draw.
fn raster_format(format: ImageFormat) -> Option<image::ImageFormat> {
    Some(match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        // A vector picture has no pixels until it is drawn at a size.
        ImageFormat::Svg => return None,
    })
}

/// The picture as a PNG file.
fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// Decodes a packed DIB (the contents of `CF_DIB` or `CF_DIBV5`) to PNG bytes.
///
/// A 32-bit DIB whose alpha channel is zero everywhere is made opaque: such bitmaps
/// keep the fourth byte reserved, and reading it as alpha would paste an invisible
/// picture.
#[must_use]
pub fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    let dib = with_masks_after_header(dib);
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib.as_ref())).ok()?;
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?;
    let image = if image.color().has_alpha() {
        let mut rgba = image.into_rgba8();
        if rgba.pixels().all(|pixel| pixel.0[3] == 0) {
            for pixel in rgba.pixels_mut() {
                pixel.0[3] = u8::MAX;
            }
        }
        DynamicImage::ImageRgba8(rgba)
    } else {
        image
    };
    encode_png(&image)
}

/// The DIB with the three colour masks after a `BITMAPV4HEADER` or `BITMAPV5HEADER`
/// that the decoder skips there.
///
/// With `BI_BITFIELDS` such a header holds its masks itself, and writers disagree on
/// whether the three are repeated after it: Windows' own `CF_DIBV5` repeats them,
/// browsers and most programs do not. The decoder always skips twelve bytes, which
/// shifts a picture written without them by three pixels and loses its last rows.
/// The bitmap's length says which it is - the pixels end the packed DIB - so a DIB
/// with no room for the masks gets them copied in.
fn with_masks_after_header(dib: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const BI_BITFIELDS: u32 = 3;
    const BITMAPV4HEADER_SIZE: u32 = 108;
    let field = |at: usize| -> Option<[u8; 4]> { dib.get(at..at + 4)?.try_into().ok() };
    let read = || -> Option<(usize, usize)> {
        let size = u32::from_le_bytes(field(0)?);
        if size < BITMAPV4HEADER_SIZE || u32::from_le_bytes(field(16)?) != BI_BITFIELDS {
            return None;
        }
        let width = u64::from(i32::from_le_bytes(field(4)?).unsigned_abs());
        let height = u64::from(i32::from_le_bytes(field(8)?).unsigned_abs());
        let bits = u64::from(u16::from_le_bytes(dib.get(14..16)?.try_into().ok()?));
        let stride = (width * bits).div_ceil(32) * 4;
        let header = usize::try_from(size).ok()?;
        let pixels = usize::try_from(stride.checked_mul(height)?).ok()?;
        (dib.len() == header.checked_add(pixels)?).then_some((header, pixels))
    };
    match read() {
        Some((header, _)) => {
            let mut fixed = Vec::with_capacity(dib.len() + 12);
            fixed.extend_from_slice(&dib[..header]);
            // The red, green and blue masks of the header, where the decoder skips.
            fixed.extend_from_slice(&dib[40..52]);
            fixed.extend_from_slice(&dib[header..]);
            std::borrow::Cow::Owned(fixed)
        }
        None => std::borrow::Cow::Borrowed(dib),
    }
}

/// Encodes a picture as a packed DIB: a `BITMAPINFOHEADER`, then 32-bit `BI_RGB`
/// rows bottom-up in blue, green, red, alpha order, which every Windows program that
/// pastes a bitmap reads. The fourth byte is reserved in `BI_RGB` and most readers
/// draw the bitmap opaque, so translucency travels in the PNG form only. `None` for
/// an empty picture or one too large to address.
#[must_use]
pub fn rgba_to_dib(rgba: &RgbaImage) -> Option<Vec<u8>> {
    let (width, height) = rgba.dimensions();
    let pixel_bytes = u64::from(width) * 4 * u64::from(height);
    if width == 0 || height == 0 || pixel_bytes > MAX_DECODED_BYTES {
        return None;
    }
    let signed_width = i32::try_from(width).ok()?;
    let signed_height = i32::try_from(height).ok()?;
    let image_size = u32::try_from(pixel_bytes).ok()?;

    let mut dib = Vec::with_capacity(BITMAPINFOHEADER_SIZE as usize + image_size as usize);
    dib.extend_from_slice(&BITMAPINFOHEADER_SIZE.to_le_bytes()); // biSize
    dib.extend_from_slice(&signed_width.to_le_bytes()); // biWidth
    // A positive height: rows are stored bottom-up, which every reader accepts.
    dib.extend_from_slice(&signed_height.to_le_bytes()); // biHeight
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&BI_RGB.to_le_bytes()); // biCompression
    dib.extend_from_slice(&image_size.to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    // Four bytes per pixel, so a row needs no padding to a DWORD boundary.
    for row in rgba.rows().rev() {
        for pixel in row {
            let [red, green, blue, alpha] = pixel.0;
            dib.extend_from_slice(&[blue, green, red, alpha]);
        }
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// A 2x2 picture with four different opaque pixels, so a flipped or swapped copy
    /// shows. Opaque because a `BI_RGB` DIB carries no alpha readers agree on.
    fn picture() -> RgbaImage {
        let mut image = RgbaImage::new(2, 2);
        image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        image.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
        image.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
        image.put_pixel(1, 1, Rgba([10, 20, 30, 255]));
        image
    }

    fn encoded(image: &RgbaImage, format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        DynamicImage::ImageRgba8(image.clone())
            .to_rgb8()
            .write_to(&mut Cursor::new(&mut bytes), format)
            .expect("the picture encodes");
        bytes
    }

    fn png_of(image: &RgbaImage) -> Vec<u8> {
        encode_png(&DynamicImage::ImageRgba8(image.clone())).expect("the picture encodes")
    }

    fn decode_png(png: &[u8]) -> RgbaImage {
        assert!(is_png(png), "the result is a PNG file");
        image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .expect("the PNG decodes")
            .to_rgba8()
    }

    /// A packed `CF_DIBV5`: a `BITMAPV5HEADER` with its masks inside the header and
    /// `BI_BITFIELDS`, the form Windows programs that keep transparency copy, with the
    /// pixels right after the header, or after the three masks repeated as Windows'
    /// own `CF_DIBV5` has them.
    fn v5_dib(image: &RgbaImage, masks_repeated: bool) -> Vec<u8> {
        let (width, height) = image.dimensions();
        let mut dib = Vec::new();
        dib.extend_from_slice(&124u32.to_le_bytes()); // bV5Size
        dib.extend_from_slice(&i32::try_from(width).unwrap().to_le_bytes());
        dib.extend_from_slice(&i32::try_from(height).unwrap().to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
        dib.extend_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dib.extend_from_slice(&(width * height * 4).to_le_bytes()); // bV5SizeImage
        dib.extend_from_slice(&[0; 16]); // resolution, colours used and important
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // red mask
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // green mask
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // blue mask
        dib.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // alpha mask
        dib.extend_from_slice(&0x7352_4742u32.to_le_bytes()); // LCS_sRGB
        dib.extend_from_slice(&[0; 36]); // endpoints
        dib.extend_from_slice(&[0; 12]); // gamma
        dib.extend_from_slice(&4u32.to_le_bytes()); // LCS_GM_IMAGES
        dib.extend_from_slice(&[0; 12]); // profile data, profile size, reserved
        assert_eq!(dib.len(), 124);
        if masks_repeated {
            let masks = dib[40..52].to_vec();
            dib.extend_from_slice(&masks);
        }
        for row in image.rows().rev() {
            for pixel in row {
                let [red, green, blue, alpha] = pixel.0;
                dib.extend_from_slice(&[blue, green, red, alpha]);
            }
        }
        dib
    }

    #[test]
    fn a_remote_copy_pastes_its_text_and_picture_and_leaves_damage_out() {
        let opaque = picture();
        let mut clear = picture();
        clear.put_pixel(1, 1, Rgba([10, 20, 30, 128]));
        let mut unused_alpha = picture();
        for pixel in unused_alpha.pixels_mut() {
            pixel.0[3] = 0;
        }
        let dib = |image: &RgbaImage| {
            ClipboardEntry::dib(rgba_to_dib(image).expect("a small picture has a DIB"))
        };
        let lines = if cfg!(windows) {
            "one\r\ntwo"
        } else {
            "one\ntwo"
        };
        // What the remote side offers, then the text and the picture that paste here.
        let cases = [
            ("a DIB", vec![dib(&opaque)], None, Some(&opaque)),
            (
                "a DIB with no alpha in use",
                vec![dib(&unused_alpha)],
                None,
                Some(&opaque),
            ),
            (
                "a DIBV5 with transparency",
                vec![ClipboardEntry::dib(v5_dib(&clear, false))],
                None,
                Some(&clear),
            ),
            (
                "a DIBV5 with its masks repeated",
                vec![ClipboardEntry::dib(v5_dib(&clear, true))],
                None,
                Some(&clear),
            ),
            (
                "text and a DIB",
                vec![ClipboardEntry::text("hello"), dib(&opaque)],
                Some("hello"),
                Some(&opaque),
            ),
            (
                "a PNG beside a damaged DIB",
                vec![
                    ClipboardEntry::dib(vec![0; 3]),
                    ClipboardEntry::png(png_of(&opaque)),
                ],
                None,
                Some(&opaque),
            ),
            (
                "text with Windows breaks",
                vec![ClipboardEntry::text("one\r\ntwo")],
                Some(lines),
                None,
            ),
            (
                "text with Unix breaks",
                vec![ClipboardEntry::text("one\ntwo")],
                Some(lines),
                None,
            ),
            ("nothing", vec![], None, None),
            ("empty text", vec![ClipboardEntry::text("")], None, None),
            (
                "a damaged DIB",
                vec![ClipboardEntry::dib(vec![40, 0, 0, 0, 1, 2])],
                None,
                None,
            ),
        ];
        let mut failures = Vec::new();
        for (case, offered, text, image) in cases {
            let item = local_item(&offered);
            let pasted_text = item.as_ref().and_then(ClipboardItem::text);
            let pasted_image = item.as_ref().and_then(|item| {
                item.entries().iter().find_map(|entry| match entry {
                    gpui::ClipboardEntry::Image(image) => Some(decode_png(&image.bytes)),
                    _ => None,
                })
            });
            if item.is_some() != (text.is_some() || image.is_some()) {
                failures.push(format!("{case}: an item is written: {}", item.is_some()));
            }
            if pasted_text.as_deref() != text {
                failures.push(format!("{case}: text {pasted_text:?}, expected {text:?}"));
            }
            if pasted_image.as_ref() != image {
                failures.push(format!(
                    "{case}: picture {pasted_image:?}, expected {image:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }

    #[test]
    fn a_local_copy_offers_only_the_forms_the_protocol_and_the_bound_allow() {
        use ClipboardKind::{Dib, Text};
        use ProtocolKind::{Rdp, Vnc};
        let image = picture();
        let dib = rgba_to_dib(&image).expect("a DIB").len();
        let with_text = |format, bytes| {
            ClipboardItem::new_entries(vec![
                gpui::ClipboardEntry::from("caption".to_owned()),
                gpui::ClipboardEntry::Image(Image::from_bytes(format, bytes)),
            ])
        };
        let png = with_text(ImageFormat::Png, png_of(&image));
        let jpeg = with_text(ImageFormat::Jpeg, encoded(&image, image::ImageFormat::Jpeg));
        let svg = with_text(ImageFormat::Svg, b"<svg/>".to_vec());
        let damaged = with_text(ImageFormat::Png, vec![1, 2]);
        let empty = ClipboardItem::new_string(String::new());
        // The copy, the protocol, the bound, the forms offered and whether the
        // picture is reported as too large.
        let cases = [
            ("nothing", &empty, Rdp, MAX_IMAGE_BYTES, vec![], false),
            ("a PNG to RDP", &png, Rdp, dib, vec![Text, Dib], false),
            ("a PNG to VNC", &png, Vnc, dib, vec![Text], false),
            ("a PNG past the bound", &png, Rdp, dib - 1, vec![Text], true),
            ("a JPEG", &jpeg, Rdp, dib, vec![Text, Dib], false),
            ("an SVG", &svg, Rdp, dib, vec![Text], false),
            ("a damaged PNG", &damaged, Rdp, dib, vec![Text], false),
        ];
        let mut failures = Vec::new();
        for (case, item, protocol, bound, kinds, too_large) in cases {
            let offer = offer_within(item, protocol, bound);
            let offered: Vec<ClipboardKind> =
                offer.entries.iter().map(|entry| entry.kind).collect();
            if offered != kinds || offer.image_too_large != too_large {
                failures.push(format!(
                    "{case}: offers {offered:?}, too large {}, expected {kinds:?}, {too_large}",
                    offer.image_too_large
                ));
            }
        }
        assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    }
}
