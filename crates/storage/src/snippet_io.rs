//! Importing and exporting saved commands as JSON or one command per line (T4/R3).
//!
//! Exporting writes a complete [`SnippetBook`] document, so names, bodies, tags,
//! folders, segmented send options and shortcuts round-trip through JSON. The text
//! form is deliberately lossy: each non-empty line is one command, which is what a
//! user pastes from a shell history or a plain command list.
//!
//! Importing never replaces the existing library: it merges into a copy, skips any
//! command whose normalised body is already present (in the library or earlier in
//! the same file), and reports how many records were imported, skipped or refused.
//! Content whose trimmed start parses as JSON is read as JSON; anything else,
//! including shell commands that begin with `[` or `{`, is read one command per
//! line. A valid JSON document of the wrong shape is refused before anything is
//! changed.

use std::collections::HashSet;
use std::path::Path;

use shellune_core::{MAX_SNIPPET_NAME_CHARS, SnippetBook, SnippetId, SnippetProblem};

/// The file shapes a snippets export can take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnippetExportFormat {
    /// A versioned [`SnippetBook`] JSON document with every stored field.
    Json,
    /// Plain text with one command per line.
    Text,
}

/// What an import changed and what it refused.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnippetImportReport {
    /// Records added to the library.
    pub imported: usize,
    /// Records skipped because their command body was already present.
    pub skipped: usize,
    /// Per-record problems, in file order.
    pub errors: Vec<String>,
}

/// Normalises a command body for duplicate detection: one newline form, no
/// surrounding whitespace.
#[must_use]
pub fn normalize_command(body: &str) -> String {
    body.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned()
}

/// Serialises the whole library as a versioned JSON document.
///
/// # Errors
///
/// Returns the JSON encode error, which in practice means a value that cannot be
/// serialised.
pub fn export_snippets_json(book: &SnippetBook) -> Result<String, String> {
    serde_json::to_string_pretty(book).map_err(|error| error.to_string())
}

/// Walks the library in display order and writes one command per non-empty line.
#[must_use]
pub fn export_snippets_text(book: &SnippetBook) -> String {
    let mut out = String::new();
    for snippet in book.snippets() {
        let body = snippet.body().replace("\r\n", "\n").replace('\r', "\n");
        for line in body.lines() {
            let line = line.trim_end();
            if line.trim().is_empty() {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Writes the library to `path` in `format`.
///
/// # Errors
///
/// Returns an encode or filesystem error with the path in the reason.
pub fn export_snippets_to_path(
    book: &SnippetBook,
    path: &Path,
    format: SnippetExportFormat,
) -> Result<(), String> {
    let content = match format {
        SnippetExportFormat::Json => export_snippets_json(book)?,
        SnippetExportFormat::Text => export_snippets_text(book),
    };
    std::fs::write(path, content).map_err(|error| format!("{}: {error}", path.display()))
}

/// Reads a JSON or text file and merges its commands into `book`.
///
/// # Errors
///
/// Returns an I/O, parse, or unsupported-version error before changing anything.
pub fn import_snippets_from_path(
    book: &SnippetBook,
    path: &Path,
) -> Result<(SnippetBook, SnippetImportReport), String> {
    import_snippets_from_path_with(book, path, |_| None)
}

/// Reads a JSON or text file and merges its commands, letting `shortcut_problem`
/// refuse an imported shortcut (for example one already bound by a built-in action).
///
/// # Errors
///
/// Returns an I/O, parse, or unsupported-version error before changing anything.
pub fn import_snippets_from_path_with(
    book: &SnippetBook,
    path: &Path,
    shortcut_problem: impl FnMut(&str) -> Option<String>,
) -> Result<(SnippetBook, SnippetImportReport), String> {
    let content =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    import_snippets_with(book, &content, shortcut_problem)
}

/// Merges the commands in `content` (JSON or one command per line) into a copy of
/// `book`.
///
/// # Errors
///
/// Returns a parse or unsupported-version error when JSON is recognised but cannot
/// be read as a valid snippet library. Malformed text lines and per-record JSON
/// problems are reported in [`SnippetImportReport::errors`] instead.
pub fn import_snippets(
    book: &SnippetBook,
    content: &str,
) -> Result<(SnippetBook, SnippetImportReport), String> {
    import_snippets_with(book, content, |_| None)
}

/// Merges `content` and lets `shortcut_problem` refuse an imported shortcut.
///
/// # Errors
///
/// Same as [`import_snippets`].
pub fn import_snippets_with(
    book: &SnippetBook,
    content: &str,
    mut shortcut_problem: impl FnMut(&str) -> Option<String>,
) -> Result<(SnippetBook, SnippetImportReport), String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let trimmed = content.trim_start();
    let mut next = book.clone();
    let mut report = SnippetImportReport::default();
    let mut seen: HashSet<String> = book
        .snippets()
        .iter()
        .map(|snippet| normalize_command(snippet.body()))
        .collect();
    let begins_like_json = trimmed.starts_with('{') || trimmed.starts_with('[');
    let is_json = begins_like_json && serde_json::from_str::<serde_json::Value>(trimmed).is_ok();
    if is_json {
        let document = if trimmed.starts_with('{') {
            serde_json::from_str::<SnippetBook>(trimmed)
        } else {
            let wrapped = format!(
                r#"{{"version":{},"snippets":{}}}"#,
                shellune_core::SNIPPETS_MAX_FORMAT_VERSION,
                trimmed
            );
            serde_json::from_str::<SnippetBook>(&wrapped)
        }
        .map_err(|error| format!("invalid snippet JSON: {error}"))?;
        document.validate()?;
        for snippet in document.snippets() {
            import_record(
                &mut next,
                &mut seen,
                snippet,
                &mut report,
                &mut shortcut_problem,
            );
        }
    } else {
        for raw_line in content.lines() {
            let command = raw_line.trim();
            if command.is_empty() {
                continue;
            }
            let normalized = normalize_command(command);
            if !seen.insert(normalized.clone()) {
                report.skipped += 1;
                continue;
            }
            let name = name_from_command(command);
            match next.create(name, command) {
                Ok(_) => report.imported += 1,
                Err(problem) => {
                    seen.remove(&normalized);
                    let preview: String = command.chars().take(24).collect();
                    report.errors.push(format!("{preview}: {problem}"));
                }
            }
        }
    }
    Ok((next, report))
}

fn import_record(
    next: &mut SnippetBook,
    seen: &mut HashSet<String>,
    source: &shellune_core::Snippet,
    report: &mut SnippetImportReport,
    shortcut_problem: &mut dyn FnMut(&str) -> Option<String>,
) {
    let normalized = normalize_command(source.body());
    if seen.contains(&normalized) {
        report.skipped += 1;
        return;
    }
    let id: SnippetId = match next.create(source.name(), source.body()) {
        Ok(id) => id,
        Err(problem) => {
            report.errors.push(format!("{}: {problem}", source.name()));
            return;
        }
    };
    let applied: Result<(), SnippetProblem> = next
        .set_labels(id, source.tags().iter().cloned(), source.folder().cloned())
        .and_then(|()| next.set_send_options(id, source.send_mode(), source.line_delay_ms_option()))
        .and_then(|()| next.set_shortcut(id, source.shortcut()));
    if let Err(problem) = applied {
        next.remove(id);
        report.errors.push(format!("{}: {problem}", source.name()));
        return;
    }
    if let Some(shortcut) = source.shortcut()
        && let Some(reason) = shortcut_problem(shortcut)
    {
        next.remove(id);
        report.errors.push(format!("{}: {reason}", source.name()));
        return;
    }
    seen.insert(normalized);
    report.imported += 1;
}

fn name_from_command(command: &str) -> String {
    let cleaned: String = command
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let name: String = cleaned
        .trim()
        .chars()
        .take(MAX_SNIPPET_NAME_CHARS)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "Imported command".to_owned()
    } else {
        name.to_owned()
    }
}
