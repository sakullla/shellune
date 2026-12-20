//! SFTP multi-format read-only preview helpers (R4).
//!
//! Handles format classification, per-format byte caps, background image decoding
//! into GPUI BGRA pixel buffers, JSON pretty-printing, RFC-4180 CSV/TSV parsing,
//! and bounded line-numbered text preparation.

use std::sync::Arc;

use shellune_ssh::{DEFAULT_PREVIEW_IMAGE_MAX_BYTES, DEFAULT_PREVIEW_TEXT_MAX_BYTES};

/// Maximum number of lines rendered in a numbered text/JSON preview to keep layout fast.
pub(crate) const PREVIEW_MAX_LINES: usize = 1_000;
/// Maximum total characters rendered in a text/Markdown/JSON preview.
pub(crate) const PREVIEW_MAX_CHARS: usize = 65_536;
/// Maximum number of CSV data rows rendered inline (excluding header).
pub(crate) const PREVIEW_MAX_CSV_ROWS: usize = 200;
/// Maximum number of CSV columns rendered inline.
pub(crate) const PREVIEW_MAX_CSV_COLS: usize = 32;
/// Maximum decoded pixel count accepted for inline image preview (36 megapixels).
const PREVIEW_MAX_IMAGE_PIXELS: u64 = 36_000_000;

/// Supported read-only preview formats (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewFormat {
    Text,
    Markdown,
    Json,
    Csv,
    Image,
}

impl PreviewFormat {
    /// Classifies a remote path or file name by its case-insensitive extension.
    #[must_use]
    pub(crate) fn detect(path: &str) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        match ext.as_deref() {
            Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff") => {
                Self::Image
            }
            Some("md" | "markdown" | "mdown" | "mkd") => Self::Markdown,
            Some("json" | "jsonl" | "geojson") => Self::Json,
            Some("csv" | "tsv") => Self::Csv,
            _ => Self::Text,
        }
    }

    /// Maximum remote file size downloaded for read-only preview of this format (R4).
    #[must_use]
    pub(crate) const fn max_bytes(self) -> u64 {
        match self {
            Self::Image => DEFAULT_PREVIEW_IMAGE_MAX_BYTES as u64,
            Self::Text | Self::Markdown | Self::Json | Self::Csv => {
                DEFAULT_PREVIEW_TEXT_MAX_BYTES as u64
            }
        }
    }

    /// Whether this path uses tab-delimited fields rather than comma-delimited fields.
    #[must_use]
    pub(crate) fn is_tsv(path: &str) -> bool {
        path.rsplit('.')
            .next()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tsv"))
    }
}

/// Zoom presets for the SFTP read-only image preview (R4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImageZoom {
    /// Scales smoothly to fit within the preview viewport without distortion.
    #[default]
    Fit,
    Percent50,
    Percent100,
    Percent200,
}

impl ImageZoom {
    /// Scale factor when displaying at an explicit percentage, or `None` for Fit.
    #[must_use]
    pub(crate) const fn scale_factor(self) -> Option<f32> {
        match self {
            Self::Fit => None,
            Self::Percent50 => Some(0.5),
            Self::Percent100 => Some(1.0),
            Self::Percent200 => Some(2.0),
        }
    }
}

/// Why an inline preview fell back to a safe explanatory notice with Download / Open Externally (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreviewFallbackKind {
    Oversized,
    Binary,
    CorruptImage,
    Failed,
}

/// Parsed CSV/TSV preview table data (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CsvTableData {
    pub(crate) headers: Vec<String>,
    pub(crate) rows: Vec<Vec<String>>,
    pub(crate) truncated: bool,
}

/// Decoded image pixel buffer in GPUI's BGRA layout, produced on a background thread (R4).
#[derive(Clone, Debug)]
pub(crate) struct DecodedImagePixels {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bgra: Arc<[u8]>,
}

impl DecodedImagePixels {
    /// Wraps these BGRA pixels into a GPU-uploadable [`gpui::RenderImage`].
    #[must_use]
    pub(crate) fn into_render_image(self) -> Arc<gpui::RenderImage> {
        Arc::new(gpui::RenderImage::from_bgra(
            gpui::size(
                gpui::DevicePixels(i32::try_from(self.width).unwrap_or(i32::MAX)),
                gpui::DevicePixels(i32::try_from(self.height).unwrap_or(i32::MAX)),
            ),
            self.bgra,
        ))
    }
}

/// Decodes raw image bytes into a BGRA buffer suitable for [`gpui::RenderImage::from_bgra`].
///
/// Designed to run on a background thread so decoding never blocks the UI or terminal.
pub(crate) fn decode_image_bgra(bytes: &[u8]) -> Result<DecodedImagePixels, String> {
    if bytes.is_empty() {
        return Err("empty image file".to_owned());
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| err.to_string())?;
    let (width, height) = reader.into_dimensions().map_err(|err| err.to_string())?;
    if width == 0 || height == 0 {
        return Err("image has zero dimensions".to_owned());
    }
    if u64::from(width).saturating_mul(u64::from(height)) > PREVIEW_MAX_IMAGE_PIXELS {
        return Err(format!(
            "image dimensions {width}x{height} exceed safe inline preview pixel budget"
        ));
    }
    let decoded = image::load_from_memory(bytes).map_err(|err| err.to_string())?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(DecodedImagePixels {
        width,
        height,
        bgra: Arc::from(bgra),
    })
}

/// Prepared non-image preview content ready for UI rendering (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreparedTextPreview {
    Markdown {
        source: String,
        truncated: bool,
    },
    NumberedLines {
        format: PreviewFormat,
        lines: Vec<String>,
        truncated: bool,
    },
    Csv(CsvTableData),
    Binary,
}

/// Prepares bounded, read-only preview content from raw file bytes for non-image formats (R4).
#[must_use]
pub(crate) fn prepare_text_preview(
    format: PreviewFormat,
    path: &str,
    raw: &[u8],
) -> PreparedTextPreview {
    // Reject obvious binary files (NUL bytes or invalid UTF-8).
    if raw.iter().take(8192).any(|&b| b == 0) {
        return PreparedTextPreview::Binary;
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return PreparedTextPreview::Binary;
    };

    match format {
        PreviewFormat::Markdown => {
            let (bounded, truncated) = truncate_chars(text, PREVIEW_MAX_CHARS);
            PreparedTextPreview::Markdown {
                source: bounded,
                truncated,
            }
        }
        PreviewFormat::Json => {
            let formatted = serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok());
            let source = formatted.as_deref().unwrap_or(text);
            let (lines, truncated) = split_bounded_lines(source);
            PreparedTextPreview::NumberedLines {
                format: PreviewFormat::Json,
                lines,
                truncated,
            }
        }
        PreviewFormat::Csv => {
            let delimiter = if PreviewFormat::is_tsv(path) {
                '\t'
            } else {
                ','
            };
            let table =
                parse_csv_table(text, delimiter, PREVIEW_MAX_CSV_ROWS, PREVIEW_MAX_CSV_COLS);
            PreparedTextPreview::Csv(table)
        }
        PreviewFormat::Text | PreviewFormat::Image => {
            let (lines, truncated) = split_bounded_lines(text);
            PreparedTextPreview::NumberedLines {
                format: PreviewFormat::Text,
                lines,
                truncated,
            }
        }
    }
}

fn truncate_chars(text: &str, limit: usize) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    for (count, ch) in text.chars().enumerate() {
        if count >= limit {
            truncated = true;
            break;
        }
        out.push(ch);
    }
    (out, truncated)
}

fn split_bounded_lines(text: &str) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut total_chars = 0usize;
    let mut truncated = false;
    for raw_line in text.lines() {
        if lines.len() >= PREVIEW_MAX_LINES || total_chars >= PREVIEW_MAX_CHARS {
            truncated = true;
            break;
        }
        let remaining = PREVIEW_MAX_CHARS - total_chars;
        let (line, line_truncated) = truncate_chars(raw_line, remaining);
        total_chars += line.chars().count();
        lines.push(line);
        if line_truncated {
            truncated = true;
            break;
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    (lines, truncated)
}

/// Parses CSV or TSV text into bounded header + row cells following RFC 4180 quoting rules.
#[must_use]
pub(crate) fn parse_csv_table(
    text: &str,
    delimiter: char,
    max_rows: usize,
    max_cols: usize,
) -> CsvTableData {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    let max_records = max_rows.saturating_add(1);

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            if current_row.len() < max_cols {
                current_row.push(std::mem::take(&mut field));
            } else {
                field.clear();
                truncated = true;
            }
        } else if ch == '\n' || ch == '\r' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            if current_row.len() < max_cols {
                current_row.push(std::mem::take(&mut field));
            } else {
                field.clear();
                truncated = true;
            }
            if !(current_row.len() == 1 && current_row[0].is_empty() && records.is_empty()) {
                records.push(std::mem::take(&mut current_row));
                if records.len() >= max_records {
                    if chars.peek().is_some() {
                        truncated = true;
                    }
                    break;
                }
            } else {
                current_row.clear();
            }
        } else {
            field.push(ch);
        }
    }

    if (!field.is_empty() || !current_row.is_empty()) && records.len() < max_records {
        if current_row.len() < max_cols {
            current_row.push(field);
        } else {
            truncated = true;
        }
        records.push(current_row);
    }

    let mut iter = records.into_iter();
    let headers = iter.next().unwrap_or_default();
    let col_count = headers.len().max(1).min(max_cols);
    let mut rows: Vec<Vec<String>> = iter
        .map(|mut row| {
            row.truncate(col_count);
            while row.len() < col_count {
                row.push(String::new());
            }
            row
        })
        .collect();
    if rows.len() > max_rows {
        rows.truncate(max_rows);
        truncated = true;
    }

    CsvTableData {
        headers,
        rows,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_detection_and_byte_limits() {
        assert_eq!(
            PreviewFormat::detect("/var/www/photo.PNG"),
            PreviewFormat::Image
        );
        assert_eq!(PreviewFormat::detect("README.md"), PreviewFormat::Markdown);
        assert_eq!(
            PreviewFormat::detect("/etc/app/config.json"),
            PreviewFormat::Json
        );
        assert_eq!(PreviewFormat::detect("report.csv"), PreviewFormat::Csv);
        assert_eq!(PreviewFormat::detect("data.tsv"), PreviewFormat::Csv);
        assert!(PreviewFormat::is_tsv("data.TSV"));
        assert_eq!(
            PreviewFormat::detect("/var/log/syslog.log"),
            PreviewFormat::Text
        );
        assert_eq!(PreviewFormat::Image.max_bytes(), 10 * 1024 * 1024);
        assert_eq!(PreviewFormat::Json.max_bytes(), 2 * 1024 * 1024);
    }

    #[test]
    fn json_pretty_prints_with_numbered_lines_and_falls_back_on_invalid_json() {
        let valid = prepare_text_preview(
            PreviewFormat::Json,
            "/tmp/a.json",
            br#"{"b":2,"a":[1,true]}"#,
        );
        match valid {
            PreparedTextPreview::NumberedLines {
                format,
                lines,
                truncated,
            } => {
                assert_eq!(format, PreviewFormat::Json);
                assert!(!truncated);
                assert!(lines.len() >= 4, "expected pretty printed lines: {lines:?}");
            }
            other => panic!("expected NumberedLines, got {other:?}"),
        }

        let invalid = prepare_text_preview(PreviewFormat::Json, "/tmp/bad.json", b"{not json");
        match invalid {
            PreparedTextPreview::NumberedLines { lines, .. } => {
                assert_eq!(lines, vec!["{not json".to_owned()]);
            }
            other => panic!("expected fallback NumberedLines, got {other:?}"),
        }
    }

    #[test]
    fn csv_handles_quoted_commas_and_truncates_rows() {
        let sample = "name,note\r\n\"Alice, Ops\",\"said \"\"hi\"\"\"\r\nBob,ok\r\nCarol,extra";
        let table = parse_csv_table(sample, ',', 2, 8);
        assert_eq!(table.headers, vec!["name", "note"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0], vec!["Alice, Ops", "said \"hi\""]);
        assert_eq!(table.rows[1], vec!["Bob", "ok"]);
        assert!(table.truncated);
    }

    #[test]
    fn binary_and_corrupt_image_fail_safely() {
        assert_eq!(
            prepare_text_preview(PreviewFormat::Text, "a.bin", &[0x00, 0x01, 0x02]),
            PreparedTextPreview::Binary
        );
        assert!(decode_image_bgra(b"not a real png").is_err());

        // Encode a tiny 2x1 PNG and verify RGBA->BGRA swap.
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([0x10, 0x20, 0x30, 0xff]));
        img.put_pixel(1, 0, image::Rgba([0xaa, 0xbb, 0xcc, 0x80]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png)
            .expect("encode png");
        let decoded = decode_image_bgra(&png.into_inner()).expect("decode png");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(&decoded.bgra[0..4], &[0x30, 0x20, 0x10, 0xff]);
        assert_eq!(&decoded.bgra[4..8], &[0xcc, 0xbb, 0xaa, 0x80]);
    }
}
