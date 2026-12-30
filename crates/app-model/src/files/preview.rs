//! SFTP multi-format preview, syntax highlighting, and inline quick-edit helpers (R4, R7).
//!
//! Handles format classification, per-format byte caps, background image decoding
//! into GPUI BGRA pixel buffers, JSON pretty-printing, RFC-4180 CSV/TSV parsing,
//! bounded line-numbered and syntax-highlighted text preparation, line-ending
//! preservation (LF/CRLF), 1 MiB + binary/UTF-8 inline-edit guards, and structured
//! Myers line-diff summaries.

use std::sync::Arc;

use shellune_core::{
    DiffOptions, SyntaxSpan, TextDiff, TextDiffKind, compute_line_diff_with_options,
    highlight_code, looks_binary,
};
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
/// Maximum file size permitted for SFTP inline quick editing (1 MiB, R7).
pub const INLINE_EDIT_MAX_BYTES: usize = 1024 * 1024;

/// Supported read-only preview formats (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewFormat {
    Text,
    Markdown,
    Json,
    Csv,
    Image,
}

impl PreviewFormat {
    /// Classifies a remote path or file name by its case-insensitive extension.
    #[must_use]
    pub fn detect(path: &str) -> Self {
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
    pub const fn max_bytes(self) -> u64 {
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
pub enum ImageZoom {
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
    pub const fn scale_factor(self) -> Option<f32> {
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
pub enum PreviewFallbackKind {
    Oversized,
    Binary,
    CorruptImage,
    Failed,
}

/// Parsed CSV/TSV preview table data (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsvTableData {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub truncated: bool,
}

/// Decoded image pixel buffer in GPUI's BGRA layout, produced on a background thread (R4).
#[derive(Clone, Debug)]
pub struct DecodedImagePixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

/// Decodes raw image bytes into a BGRA buffer suitable for GPUI's `RenderImage::from_bgra`.
///
/// Designed to run on a background thread so decoding never blocks the UI or terminal.
pub fn decode_image_bgra(bytes: &[u8]) -> Result<DecodedImagePixels, String> {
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
pub enum PreparedTextPreview {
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
pub fn prepare_text_preview(format: PreviewFormat, path: &str, raw: &[u8]) -> PreparedTextPreview {
    // Reject obvious binary files (NUL bytes or invalid UTF-8).
    if looks_binary(raw) {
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

/// Dominant line-ending convention detected in a text file (R7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    /// Unix line feed (`\n`).
    #[default]
    Lf,
    /// Windows carriage return + line feed (`\r\n`).
    Crlf,
}

impl LineEnding {
    /// Detects the dominant line ending in `text`.
    ///
    /// Empty or single-line files default to [`Self::Lf`]. Mixed files select
    /// [`Self::Crlf`] only when `\r\n` occurrences strictly outnumber bare `\n`.
    #[must_use]
    pub fn detect(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut lf_count = 0usize;
        let mut crlf_count = 0usize;
        for (idx, &byte) in bytes.iter().enumerate() {
            if byte == b'\n' {
                if idx > 0 && bytes[idx - 1] == b'\r' {
                    crlf_count += 1;
                } else {
                    lf_count += 1;
                }
            }
        }
        if crlf_count > lf_count {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    /// The raw newline sequence for this convention (`"\n"` or `"\r\n"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    /// Short uppercase display label (`"LF"` or `"CRLF"`).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::Crlf => "CRLF",
        }
    }

    /// Normalizes `\r\n` sequences to `\n` for editor buffers and line-level diffing.
    #[must_use]
    pub fn normalize_to_lf(text: &str) -> String {
        if !text.contains("\r\n") {
            return text.to_owned();
        }
        text.replace("\r\n", "\n")
    }

    /// Normalizes `text` and serializes it with this line-ending convention without
    /// doubling `\r` into `\r\r\n`.
    #[must_use]
    pub fn apply(self, text: &str) -> String {
        let lf = Self::normalize_to_lf(text);
        match self {
            Self::Lf => lf,
            Self::Crlf => {
                if !lf.contains('\n') {
                    lf
                } else {
                    lf.replace('\n', "\r\n")
                }
            }
        }
    }

    /// Exact UTF-8 byte length that an already LF-normalized string will have once
    /// serialized with this line ending.
    #[must_use]
    fn serialized_len_from_lf(self, text_lf: &str) -> usize {
        match self {
            Self::Lf => text_lf.len(),
            Self::Crlf => text_lf
                .len()
                .saturating_add(text_lf.bytes().filter(|&b| b == b'\n').count()),
        }
    }
}

/// Maps a remote or local file path/name to a `shellune_core::syntax::highlight_code`
/// language identifier, or `None` for plain text (R7).
#[must_use]
pub fn detect_syntax_language(path: &str) -> Option<&'static str> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if name.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();

    // Special basenames and dotfiles without a conventional language extension.
    if lower == "dockerfile"
        || lower == "containerfile"
        || lower.starts_with("dockerfile.")
        || lower.starts_with("containerfile.")
    {
        return Some("dockerfile");
    }
    if lower == ".env" || lower.starts_with(".env.") {
        return Some("env");
    }
    if lower == "nginx.conf" || lower == "haproxy.cfg" {
        return Some("nginx");
    }
    if matches!(
        lower.as_str(),
        ".bashrc"
            | ".bash_profile"
            | ".bash_logout"
            | ".bash_aliases"
            | ".profile"
            | ".zshrc"
            | ".zprofile"
            | ".zshenv"
            | ".zlogin"
            | ".zlogout"
            | ".envrc"
            | "bashrc"
            | "zshrc"
            | "profile"
    ) {
        return Some("sh");
    }
    if matches!(lower.as_str(), "cargo.lock" | "pipfile") {
        return Some("toml");
    }
    if matches!(
        lower.as_str(),
        ".gitconfig" | ".editorconfig" | ".npmrc" | ".yarnrc" | ".pypirc" | ".my.cnf"
    ) {
        return Some("ini");
    }

    let (stem, ext) = lower.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    match ext {
        "sh" | "bash" | "zsh" | "fish" | "ash" | "dash" | "ksh" => Some("sh"),
        "ps1" | "psm1" | "psd1" | "pwsh" => Some("pwsh"),
        "json" | "jsonl" | "geojson" | "ndjson" | "webmanifest" => Some("json"),
        "jsonc" => Some("jsonc"),
        "yaml" | "yml" => Some("yaml"),
        "toml" => Some("toml"),
        "sql" | "psql" | "mysql" | "sqlite" | "ddl" | "dml" => Some("sql"),
        "conf" | "nginx" | "haproxy" | "vhost" => Some("nginx"),
        "dockerfile" | "containerfile" => Some("dockerfile"),
        "py" | "pyi" | "pyw" | "wsgi" => Some("python"),
        "rs" => Some("rust"),
        "js" | "jsx" | "mjs" | "cjs" => Some("js"),
        "ts" | "tsx" | "mts" | "cts" => Some("ts"),
        "go" => Some("go"),
        "diff" | "patch" => Some("diff"),
        "env" | "dotenv" => Some("env"),
        "service" | "socket" | "timer" | "target" | "mount" | "automount" | "path" | "slice"
        | "scope" | "unit" | "systemd" => Some("systemd"),
        "ini" | "cfg" | "cnf" | "properties" | "desktop" | "repo" => Some("ini"),
        "hcl" | "tf" | "tfvars" | "nomad" => Some("hcl"),
        _ => None,
    }
}

/// One preview line paired with contiguous UTF-8 byte spans from `highlight_code` (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightedLine {
    pub text: String,
    pub spans: Vec<SyntaxSpan>,
}

/// Highlights `lines` as one multi-line document via `shellune_core::syntax::highlight_code`
/// and splits the resulting byte spans into line-local `0..line.len()` offsets (R7).
///
/// Running the tokenizer on the joined text preserves multi-line comments and strings
/// across line boundaries.
#[must_use]
pub fn highlight_preview_lines(language: Option<&str>, lines: &[String]) -> Vec<HighlightedLine> {
    if lines.is_empty() {
        return Vec::new();
    }
    let total_len: usize = lines
        .iter()
        .map(String::len)
        .sum::<usize>()
        .saturating_add(lines.len().saturating_sub(1));
    let mut joined = String::with_capacity(total_len);
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            joined.push('\n');
        }
        joined.push_str(line);
    }

    let all_spans = highlight_code(language, &joined);
    let mut out = Vec::with_capacity(lines.len());
    let mut span_idx = 0usize;
    let mut line_start = 0usize;

    for line in lines {
        let line_end = line_start + line.len();
        let mut line_spans = Vec::new();
        if line_start < line_end {
            while span_idx < all_spans.len() && all_spans[span_idx].end <= line_start {
                span_idx += 1;
            }
            while span_idx < all_spans.len() && all_spans[span_idx].start < line_end {
                let span = all_spans[span_idx];
                let seg_start = span.start.max(line_start) - line_start;
                let seg_end = span.end.min(line_end) - line_start;
                if seg_start < seg_end {
                    line_spans.push(SyntaxSpan {
                        start: seg_start,
                        end: seg_end,
                        kind: span.kind,
                    });
                }
                if span.end <= line_end {
                    span_idx += 1;
                } else {
                    break;
                }
            }
        }
        out.push(HighlightedLine {
            text: line.clone(),
            spans: line_spans,
        });
        line_start = line_end + 1;
    }

    out
}

/// Syntax-highlighted preview lines with detected language and original line ending (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightedTextPreview {
    pub format: PreviewFormat,
    pub language: Option<&'static str>,
    pub line_ending: LineEnding,
    pub lines: Vec<HighlightedLine>,
    pub truncated: bool,
}

/// Prepared non-image preview content carrying syntax highlighting and [`LineEnding`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparedRichTextPreview {
    Markdown {
        source: String,
        line_ending: LineEnding,
        truncated: bool,
    },
    HighlightedLines(HighlightedTextPreview),
    Csv {
        table: CsvTableData,
        line_ending: LineEnding,
    },
    Binary,
}

/// Prepares bounded preview content with syntax highlighting and detected [`LineEnding`] (R7).
#[must_use]
pub fn prepare_highlighted_preview(
    format: PreviewFormat,
    path: &str,
    raw: &[u8],
) -> PreparedRichTextPreview {
    if looks_binary(raw) {
        return PreparedRichTextPreview::Binary;
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return PreparedRichTextPreview::Binary;
    };
    let line_ending = LineEnding::detect(text);

    match format {
        PreviewFormat::Markdown => {
            let (bounded, truncated) = truncate_chars(text, PREVIEW_MAX_CHARS);
            PreparedRichTextPreview::Markdown {
                source: bounded,
                line_ending,
                truncated,
            }
        }
        PreviewFormat::Json => {
            let formatted = serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok());
            let source = formatted.as_deref().unwrap_or(text);
            let (raw_lines, truncated) = split_bounded_lines(source);
            let language = detect_syntax_language(path).or(Some("json"));
            let lines = highlight_preview_lines(language, &raw_lines);
            PreparedRichTextPreview::HighlightedLines(HighlightedTextPreview {
                format: PreviewFormat::Json,
                language,
                line_ending,
                lines,
                truncated,
            })
        }
        PreviewFormat::Csv => {
            let delimiter = if PreviewFormat::is_tsv(path) {
                '\t'
            } else {
                ','
            };
            let table =
                parse_csv_table(text, delimiter, PREVIEW_MAX_CSV_ROWS, PREVIEW_MAX_CSV_COLS);
            PreparedRichTextPreview::Csv { table, line_ending }
        }
        PreviewFormat::Text | PreviewFormat::Image => {
            let (raw_lines, truncated) = split_bounded_lines(text);
            let language = detect_syntax_language(path);
            let lines = highlight_preview_lines(language, &raw_lines);
            PreparedRichTextPreview::HighlightedLines(HighlightedTextPreview {
                format: PreviewFormat::Text,
                language,
                line_ending,
                lines,
                truncated,
            })
        }
    }
}

/// Why a file is rejected from the SFTP inline quick editor (R7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineEditGuardError {
    /// File exceeds [`INLINE_EDIT_MAX_BYTES`] (1 MiB).
    Oversized { size_bytes: u64, max_bytes: usize },
    /// File contains NUL bytes or is an image/binary format.
    Binary,
    /// File is not valid UTF-8 and cannot be safely edited inline.
    InvalidUtf8,
}

impl InlineEditGuardError {
    /// Maps this guard refusal onto the read-only preview fallback category for UI notices.
    #[must_use]
    pub const fn fallback_kind(self) -> PreviewFallbackKind {
        match self {
            Self::Oversized { .. } => PreviewFallbackKind::Oversized,
            Self::Binary | Self::InvalidUtf8 => PreviewFallbackKind::Binary,
        }
    }
}

/// Checks whether a file of `size_bytes` is within [`INLINE_EDIT_MAX_BYTES`] (1 MiB, R7).
pub const fn check_inline_edit_size(size_bytes: u64) -> Result<(), InlineEditGuardError> {
    if size_bytes > INLINE_EDIT_MAX_BYTES as u64 {
        Err(InlineEditGuardError::Oversized {
            size_bytes,
            max_bytes: INLINE_EDIT_MAX_BYTES,
        })
    } else {
        Ok(())
    }
}

/// Validates that `path` and `raw` bytes may safely enter the SFTP inline editor (R7).
///
/// Enforces [`INLINE_EDIT_MAX_BYTES`] (1 MiB), rejects image extensions, and rejects NUL
/// bytes or invalid UTF-8 via `shellune_core::diff::looks_binary`.
pub fn check_inline_editable<'a>(
    path: &str,
    raw: &'a [u8],
) -> Result<&'a str, InlineEditGuardError> {
    check_inline_edit_size(raw.len() as u64)?;
    if PreviewFormat::detect(path) == PreviewFormat::Image {
        return Err(InlineEditGuardError::Binary);
    }
    if looks_binary(raw) {
        return if raw.contains(&0) {
            Err(InlineEditGuardError::Binary)
        } else {
            Err(InlineEditGuardError::InvalidUtf8)
        };
    }
    std::str::from_utf8(raw).map_err(|_| InlineEditGuardError::InvalidUtf8)
}

/// Loaded UTF-8 text document prepared for SFTP inline quick editing (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineEditDocument {
    /// Remote or local path of the file being edited.
    pub path: String,
    /// Syntax language key detected from `path` for `highlight_code`.
    pub language: Option<&'static str>,
    /// Dominant line ending detected in the original bytes (restored on save).
    pub line_ending: LineEnding,
    /// Original file content normalized to LF (`\n`) for editing and diffing.
    pub original_lf: String,
    /// SHA-256 digest of the original raw bytes loaded from disk/remote.
    pub original_sha256: [u8; 32],
}

/// Structured change summary and line diff for an SFTP inline edit draft (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineEditDiff {
    /// Myers line-level diff computed via `shellune_core::diff::compute_line_diff`.
    pub diff: TextDiff,
    /// Line ending convention that will be written when saving.
    pub line_ending: LineEnding,
    /// Exact UTF-8 byte length after restoring `line_ending`.
    pub output_bytes: usize,
    /// Whether the serialized draft exceeds [`INLINE_EDIT_MAX_BYTES`].
    pub exceeds_max_bytes: bool,
    /// True when the LF-normalized draft differs from the baseline (including trailing newline).
    pub text_changed: bool,
    /// True when only adding or removing a trailing newline changed.
    pub trailing_newline_changed: bool,
}

impl InlineEditDiff {
    /// High-level classification of the underlying line diff.
    #[must_use]
    pub fn kind(&self) -> TextDiffKind {
        self.diff.kind()
    }

    /// Whether saving this draft would modify the text content.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.text_changed || self.diff.has_changes()
    }

    /// Number of added lines reported by the line diff.
    #[must_use]
    pub const fn added_lines(&self) -> usize {
        self.diff.added
    }

    /// Number of removed lines reported by the line diff.
    #[must_use]
    pub const fn removed_lines(&self) -> usize {
        self.diff.removed
    }

    /// Number of unified diff hunks.
    #[must_use]
    pub fn hunk_count(&self) -> usize {
        self.diff.hunks.len()
    }
}

impl InlineEditDocument {
    /// Validates `raw` against size/binary/UTF-8 guards and constructs an inline-edit baseline.
    pub fn from_bytes(path: impl Into<String>, raw: &[u8]) -> Result<Self, InlineEditGuardError> {
        let path = path.into();
        let text = check_inline_editable(&path, raw)?;
        let line_ending = LineEnding::detect(text);
        let original_lf = LineEnding::normalize_to_lf(text);
        let language = detect_syntax_language(&path);
        let original_sha256 = super::external_edit::sha256_bytes(raw);
        Ok(Self {
            path,
            language,
            line_ending,
            original_lf,
            original_sha256,
        })
    }

    /// Whether `draft` differs from the loaded baseline after normalizing line endings.
    #[must_use]
    pub fn is_dirty(&self, draft: &str) -> bool {
        LineEnding::normalize_to_lf(draft) != self.original_lf
    }

    /// Normalizes `draft` and restores the original file's [`LineEnding`] (LF or CRLF).
    #[must_use]
    pub fn normalize_draft(&self, draft: &str) -> String {
        self.line_ending.apply(draft)
    }

    /// Serializes `draft` with the preserved [`LineEnding`] and enforces [`INLINE_EDIT_MAX_BYTES`].
    pub fn prepare_save_bytes(&self, draft: &str) -> Result<Vec<u8>, InlineEditGuardError> {
        let bytes = self.normalize_draft(draft).into_bytes();
        check_inline_edit_size(bytes.len() as u64)?;
        Ok(bytes)
    }

    /// Computes a structured change summary and Myers line diff against the loaded baseline.
    #[must_use]
    pub fn diff(&self, draft: &str) -> InlineEditDiff {
        self.diff_with_options(draft, DiffOptions::default())
    }

    /// Computes a structured change summary and Myers line diff with custom [`DiffOptions`].
    #[must_use]
    pub fn diff_with_options(&self, draft: &str, options: DiffOptions) -> InlineEditDiff {
        compute_inline_diff(&self.original_lf, draft, self.line_ending, options)
    }

    /// Computes a line diff between a freshly fetched remote snapshot (`remote_raw`) and
    /// `draft` for conflict inspection before overwriting (R7).
    pub fn diff_against_remote(
        &self,
        remote_raw: &[u8],
        draft: &str,
    ) -> Result<InlineEditDiff, InlineEditGuardError> {
        let remote_text = check_inline_editable(&self.path, remote_raw)?;
        let remote_lf = LineEnding::normalize_to_lf(remote_text);
        Ok(compute_inline_diff(
            &remote_lf,
            draft,
            self.line_ending,
            DiffOptions::default(),
        ))
    }

    /// Highlights a bounded preview of `draft` using this document's detected syntax language.
    #[must_use]
    pub fn highlight_draft(&self, draft: &str) -> (Vec<HighlightedLine>, bool) {
        let draft_lf = LineEnding::normalize_to_lf(draft);
        let (raw_lines, truncated) = split_bounded_lines(&draft_lf);
        (
            highlight_preview_lines(self.language, &raw_lines),
            truncated,
        )
    }
}

fn compute_inline_diff(
    baseline_lf: &str,
    draft: &str,
    line_ending: LineEnding,
    options: DiffOptions,
) -> InlineEditDiff {
    let draft_lf = LineEnding::normalize_to_lf(draft);
    let text_changed = draft_lf != baseline_lf;
    let diff = compute_line_diff_with_options(baseline_lf, &draft_lf, options);
    let trailing_newline_changed = text_changed
        && !diff.has_changes()
        && (baseline_lf.ends_with('\n') != draft_lf.ends_with('\n'));
    let output_bytes = line_ending.serialized_len_from_lf(&draft_lf);
    let exceeds_max_bytes = output_bytes > INLINE_EDIT_MAX_BYTES;
    InlineEditDiff {
        diff,
        line_ending,
        output_bytes,
        exceeds_max_bytes,
        text_changed,
        trailing_newline_changed,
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
pub(crate) fn verify_preview_and_inline_edit_model() {
    use shellune_core::{DiffLineKind, SyntaxKind};

    // 1. Language detection table covering filenames, dotfiles, case-insensitivity,
    //    Windows/Unix paths, all 15 tokenizer languages, and plain fallbacks.
    let lang_cases = [
        ("/etc/nginx/nginx.conf", Some("nginx")),
        ("/etc/nginx/conf.d/SITE.CONF", Some("nginx")),
        ("/etc/haproxy/haproxy.cfg", Some("nginx")),
        ("/srv/app/.env", Some("env")),
        ("/srv/app/.env.production", Some("env")),
        ("/srv/app/staging.env", Some("env")),
        ("/etc/systemd/system/web.service", Some("systemd")),
        ("/etc/app/settings.ini", Some("ini")),
        ("/home/ops/.gitconfig", Some("ini")),
        ("/srv/app/Dockerfile", Some("dockerfile")),
        ("/srv/app/Dockerfile.prod", Some("dockerfile")),
        ("/srv/app/api.dockerfile", Some("dockerfile")),
        ("/srv/app/docker-compose.yml", Some("yaml")),
        ("/srv/app/k8s.YAML", Some("yaml")),
        ("/srv/app/Cargo.toml", Some("toml")),
        ("/srv/app/Cargo.lock", Some("toml")),
        ("/srv/app/package.json", Some("json")),
        ("/srv/app/tsconfig.jsonc", Some("jsonc")),
        ("/srv/app/deploy.sh", Some("sh")),
        ("/home/ops/.bashrc", Some("sh")),
        (r"C:\ops\scripts\Backup.PS1", Some("pwsh")),
        ("/srv/app/schema.sql", Some("sql")),
        ("/srv/app/worker.py", Some("python")),
        ("/srv/app/src/main.rs", Some("rust")),
        ("/srv/app/index.tsx", Some("ts")),
        ("/srv/app/server.mjs", Some("js")),
        ("/srv/app/cmd/main.go", Some("go")),
        ("/srv/app/hotfix.patch", Some("diff")),
        ("/srv/app/infra/main.tf", Some("hcl")),
        ("/var/log/syslog.log", None),
        ("/srv/app/README.md", None),
        ("/srv/app/report.csv", None),
        ("/srv/app/notes.txt", None),
        ("/srv/app/LICENSE", None),
        ("/srv/app/.unknown", None),
        ("", None),
    ];
    for (path, expected) in lang_cases {
        assert_eq!(
            detect_syntax_language(path),
            expected,
            "unexpected syntax language for {path}"
        );
    }

    // 2. Highlighted preview lines: real syntax spans, full UTF-8 byte coverage,
    //    multi-line block comments spanning lines, JSON pretty + highlight, and Plain fallback.
    let rs_raw = b"/* multi-line\n * \xE4\xB8\xAD\xE6\x96\x87 comment\n */\r\nfn main() {\r\n    let count = 42;\r\n}\r\n";
    let PreparedRichTextPreview::HighlightedLines(rs_preview) =
        prepare_highlighted_preview(PreviewFormat::Text, "/srv/main.rs", rs_raw)
    else {
        panic!("expected HighlightedLines for rust source");
    };
    assert_eq!(rs_preview.language, Some("rust"));
    assert_eq!(rs_preview.line_ending, LineEnding::Crlf);
    assert!(!rs_preview.truncated);
    assert_eq!(rs_preview.lines.len(), 6);
    for (idx, line) in rs_preview.lines.iter().enumerate() {
        let mut cursor = 0usize;
        for span in &line.spans {
            assert_eq!(span.start, cursor, "gap on line {idx}: {line:?}");
            assert!(span.start < span.end, "empty span on line {idx}");
            assert!(line.text.is_char_boundary(span.start));
            assert!(line.text.is_char_boundary(span.end));
            cursor = span.end;
        }
        assert_eq!(cursor, line.text.len(), "uncovered bytes on line {idx}");
    }
    // Line 1 (" * 中文 comment") must stay SyntaxKind::Comment across line boundary.
    assert!(
        rs_preview.lines[1]
            .spans
            .iter()
            .all(|span| span.kind == SyntaxKind::Comment),
        "multi-line block comment must carry onto continuation line: {:?}",
        rs_preview.lines[1]
    );
    // Line 3 ("fn main() {") must classify `fn` as Keyword; line 4 classifies `42` as Number.
    assert!(rs_preview.lines[3].spans.iter().any(
        |s| s.kind == SyntaxKind::Keyword && &rs_preview.lines[3].text[s.start..s.end] == "fn"
    ));
    assert!(
        rs_preview.lines[4]
            .spans
            .iter()
            .any(|s| s.kind == SyntaxKind::Number
                && &rs_preview.lines[4].text[s.start..s.end] == "42")
    );

    // JSON preview pretty-prints, detects CRLF, and highlights keys/values.
    let json_raw = b"{\"port\":8080,\"tls\":true}\r\n";
    let PreparedRichTextPreview::HighlightedLines(json_preview) =
        prepare_highlighted_preview(PreviewFormat::Json, "/etc/app.json", json_raw)
    else {
        panic!("expected HighlightedLines for JSON");
    };
    assert_eq!(json_preview.format, PreviewFormat::Json);
    assert_eq!(json_preview.language, Some("json"));
    assert_eq!(json_preview.line_ending, LineEnding::Crlf);
    assert!(
        json_preview.lines.len() >= 4,
        "JSON should be pretty-printed"
    );
    assert!(
        json_preview
            .lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.kind == SyntaxKind::Key)
    );

    // Plain `.log` emits only Plain spans and preserves LF.
    let PreparedRichTextPreview::HighlightedLines(log_preview) =
        prepare_highlighted_preview(PreviewFormat::Text, "/var/log/app.log", b"ok\nwarn\n")
    else {
        panic!("expected HighlightedLines for log");
    };
    assert_eq!(log_preview.language, None);
    assert_eq!(log_preview.line_ending, LineEnding::Lf);
    assert!(
        log_preview
            .lines
            .iter()
            .flat_map(|l| &l.spans)
            .all(|s| s.kind == SyntaxKind::Plain)
    );

    // Markdown & CSV rich previews retain original line ending; legacy prepare_text_preview stays intact.
    assert!(matches!(
        prepare_highlighted_preview(PreviewFormat::Markdown, "README.md", b"# Hi\r\n"),
        PreparedRichTextPreview::Markdown {
            line_ending: LineEnding::Crlf,
            truncated: false,
            ..
        }
    ));
    assert!(matches!(
        prepare_highlighted_preview(PreviewFormat::Csv, "metrics.tsv", b"k\tv\r\na\t1\r\n"),
        PreparedRichTextPreview::Csv {
            line_ending: LineEnding::Crlf,
            ..
        }
    ));
    assert!(matches!(
        prepare_text_preview(PreviewFormat::Text, "a.txt", b"hello\n"),
        PreparedTextPreview::NumberedLines {
            format: PreviewFormat::Text,
            ..
        }
    ));

    // 3. LineEnding detection and LF/CRLF roundtrip fidelity (including no-trailing-newline
    //    and mixed pasted CRLF normalization without `\r\r\n`).
    let ending_cases = [
        ("", LineEnding::Lf),
        ("single line", LineEnding::Lf),
        ("a\nb\n", LineEnding::Lf),
        ("a\r\nb\r\n", LineEnding::Crlf),
        ("a\r\nb", LineEnding::Crlf),
        ("a\r\nb\nc\r\n", LineEnding::Crlf),
        ("a\nb\r\nc\n", LineEnding::Lf),
        ("a\r\nb\n", LineEnding::Lf),
    ];
    for (sample, expected) in ending_cases {
        assert_eq!(LineEnding::detect(sample), expected, "sample={sample:?}");
    }
    assert_eq!(LineEnding::Lf.as_str(), "\n");
    assert_eq!(LineEnding::Crlf.as_str(), "\r\n");
    assert_eq!(LineEnding::Lf.label(), "LF");
    assert_eq!(LineEnding::Crlf.label(), "CRLF");

    let crlf_orig = b"HOST=127.0.0.1\r\nPORT=8080\r\n";
    let crlf_doc = InlineEditDocument::from_bytes("/srv/.env", crlf_orig).expect("crlf doc");
    assert_eq!(crlf_doc.language, Some("env"));
    assert_eq!(crlf_doc.line_ending, LineEnding::Crlf);
    assert_eq!(crlf_doc.original_lf, "HOST=127.0.0.1\nPORT=8080\n");
    assert!(!crlf_doc.is_dirty(&crlf_doc.original_lf));
    assert_eq!(
        crlf_doc
            .prepare_save_bytes(&crlf_doc.original_lf)
            .expect("roundtrip"),
        crlf_orig
    );
    // Mixed pasted CRLF + LF into CRLF document must not double `\r` into `\r\r\n`.
    let edited_mixed = "HOST=0.0.0.0\r\nPORT=9090\nDEBUG=1\n";
    let saved_crlf = crlf_doc
        .prepare_save_bytes(edited_mixed)
        .expect("save crlf");
    assert_eq!(saved_crlf, b"HOST=0.0.0.0\r\nPORT=9090\r\nDEBUG=1\r\n");

    // LF document without trailing newline stays exact LF without trailing newline.
    let lf_orig = b"listen 80;\nserver_name example.com;";
    let lf_doc = InlineEditDocument::from_bytes("/etc/nginx/site.conf", lf_orig).expect("lf doc");
    assert_eq!(lf_doc.line_ending, LineEnding::Lf);
    assert_eq!(
        lf_doc
            .prepare_save_bytes("listen 443;\r\nserver_name example.com;")
            .expect("save lf"),
        b"listen 443;\nserver_name example.com;"
    );

    // 4. 1 MiB size guard and binary/UTF-8 guard (including NUL past 8 KiB & image ext).
    assert_eq!(INLINE_EDIT_MAX_BYTES, 1024 * 1024);
    let exact_limit = vec![b'a'; INLINE_EDIT_MAX_BYTES];
    assert!(InlineEditDocument::from_bytes("big.txt", &exact_limit).is_ok());
    let over_limit = vec![b'a'; INLINE_EDIT_MAX_BYTES + 1];
    let over_err = InlineEditDocument::from_bytes("too-big.txt", &over_limit).unwrap_err();
    assert_eq!(
        over_err,
        InlineEditGuardError::Oversized {
            size_bytes: (INLINE_EDIT_MAX_BYTES + 1) as u64,
            max_bytes: INLINE_EDIT_MAX_BYTES,
        }
    );
    assert_eq!(over_err.fallback_kind(), PreviewFallbackKind::Oversized);

    // Draft growing past 1 MiB is rejected on save and flagged in diff summary.
    let grew_past_limit = "a".repeat(INLINE_EDIT_MAX_BYTES + 1);
    let over_diff = lf_doc.diff(&grew_past_limit);
    assert!(over_diff.exceeds_max_bytes);
    assert!(matches!(
        lf_doc.prepare_save_bytes(&grew_past_limit),
        Err(InlineEditGuardError::Oversized { .. })
    ));

    // Early NUL, late NUL (>8 KiB), invalid UTF-8, and image extension all rejected.
    assert_eq!(
        InlineEditDocument::from_bytes("bin.dat", b"abc\0def"),
        Err(InlineEditGuardError::Binary)
    );
    let mut late_nul = vec![b'x'; 10_000];
    late_nul[9_500] = 0;
    assert_eq!(
        InlineEditDocument::from_bytes("late.dat", &late_nul),
        Err(InlineEditGuardError::Binary)
    );
    assert_eq!(
        prepare_highlighted_preview(PreviewFormat::Text, "late.dat", &late_nul),
        PreparedRichTextPreview::Binary
    );
    let bad_utf8_err = InlineEditDocument::from_bytes("latin1.txt", &[0x80, 0xff]).unwrap_err();
    assert_eq!(bad_utf8_err, InlineEditGuardError::InvalidUtf8);
    assert_eq!(bad_utf8_err.fallback_kind(), PreviewFallbackKind::Binary);
    assert_eq!(
        InlineEditDocument::from_bytes("photo.png", b"not-binary-bytes"),
        Err(InlineEditGuardError::Binary)
    );

    // 5. Diff generation: unchanged, modified hunks, new file, trailing-newline-only,
    //    truncated large diff, highlight_draft, and conflict diff against remote.
    let unchanged = crlf_doc.diff(&crlf_doc.original_lf);
    assert!(!unchanged.has_changes());
    assert_eq!(unchanged.kind(), TextDiffKind::Unchanged);
    assert_eq!(unchanged.output_bytes, crlf_orig.len());
    assert!(!unchanged.exceeds_max_bytes);

    let modified = crlf_doc.diff("HOST=127.0.0.1\nPORT=9090\nTLS=true\n");
    assert!(modified.has_changes());
    assert_eq!(modified.kind(), TextDiffKind::Modified);
    assert_eq!(modified.removed_lines(), 1);
    assert_eq!(modified.added_lines(), 2);
    assert_eq!(modified.hunk_count(), 1);
    assert_eq!(
        modified.output_bytes,
        "HOST=127.0.0.1\r\nPORT=9090\r\nTLS=true\r\n".len()
    );
    assert!(
        modified.diff.hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Removed && l.text == "PORT=8080")
    );
    assert!(
        modified.diff.hunks[0]
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.text == "TLS=true")
    );

    let empty_doc = InlineEditDocument::from_bytes("new.yaml", b"").expect("empty");
    let new_diff = empty_doc.diff("replicas: 3\n");
    assert_eq!(new_diff.kind(), TextDiffKind::NewFile);
    assert_eq!(new_diff.added_lines(), 1);

    let trailing_only = lf_doc.diff("listen 80;\nserver_name example.com;\n");
    assert!(trailing_only.text_changed);
    assert!(trailing_only.trailing_newline_changed);
    assert!(trailing_only.has_changes());

    let trunc = crlf_doc.diff_with_options(
        "a\nb\nc\nd\n",
        DiffOptions {
            context_lines: 1,
            max_lines: 2,
        },
    );
    assert_eq!(trunc.kind(), TextDiffKind::Truncated);
    assert!(trunc.diff.truncated);

    let (draft_lines, draft_truncated) = crlf_doc.highlight_draft("PORT=9090\n");
    assert!(!draft_truncated);
    assert_eq!(draft_lines.len(), 1);
    assert!(
        draft_lines[0]
            .spans
            .iter()
            .any(|s| s.kind == SyntaxKind::Key)
    );

    let conflict_diff = crlf_doc
        .diff_against_remote(
            b"HOST=10.0.0.1\r\nPORT=8080\r\n",
            "HOST=127.0.0.1\nPORT=9090\n",
        )
        .expect("conflict diff");
    assert_eq!(conflict_diff.kind(), TextDiffKind::Modified);
    assert_eq!(conflict_diff.removed_lines(), 2);
    assert_eq!(conflict_diff.added_lines(), 2);
    assert_eq!(
        crlf_doc.diff_against_remote(b"\0bin", "HOST=127.0.0.1\n"),
        Err(InlineEditGuardError::Binary)
    );
}
