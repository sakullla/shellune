//! Runbook notes: Markdown operational notes scoped globally or to a saved host
//! or group, with code block extraction and dangling-scope detection (R2, R3, R4).
//!
//! A note is ordinary plaintext documentation, never a secret store: the model
//! deliberately carries no field for a password, passphrase, private key or token,
//! and every record is strictly validated on create, edit and load.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::group::{GroupBook, GroupPath};
use crate::ids::{HostId, NoteId};

/// The format version this build writes for `notes.json`.
pub const NOTES_FORMAT_VERSION: u32 = 1;

/// Maximum length of a note title, in Unicode scalar values.
pub const MAX_NOTE_TITLE_CHARS: usize = 120;

/// Maximum length of a note Markdown body, in Unicode scalar values.
pub const MAX_NOTE_BODY_CHARS: usize = 64_000;

/// Maximum number of tags per note.
pub const MAX_NOTE_TAGS: usize = 16;

/// Maximum length of a single tag, in Unicode scalar values.
pub const MAX_NOTE_TAG_CHARS: usize = 32;

/// Maximum number of user-defined custom note templates in a [`NoteBook`].
pub const MAX_NOTE_TEMPLATES: usize = 64;

/// Maximum length of a custom note template display name, in Unicode scalar values.
pub const MAX_NOTE_TEMPLATE_NAME_CHARS: usize = 64;

/// Why a note cannot be created, edited or read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoteProblem {
    /// The title is empty or only whitespace.
    #[error("a runbook note needs a title")]
    EmptyTitle,
    /// The title exceeds [`MAX_NOTE_TITLE_CHARS`].
    #[error("the note title is longer than {max} characters; shorten it and save again")]
    TitleTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The title contains a control character (newline, tab, NUL, ...).
    #[error("the note title contains a control character")]
    ControlCharacterInTitle,
    /// The Markdown body exceeds [`MAX_NOTE_BODY_CHARS`].
    #[error("the note body is longer than {max} characters; shorten it and save again")]
    BodyTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// Too many tags were supplied for one note.
    #[error("a note can have at most {max} tags")]
    TooManyTags {
        /// The limit that applies.
        max: usize,
    },
    /// One of the tags is empty or only whitespace.
    #[error("a note tag cannot be empty")]
    EmptyTag,
    /// One of the tags exceeds [`MAX_NOTE_TAG_CHARS`].
    #[error("a note tag is longer than {max} characters")]
    TagTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// One of the tags contains a control character.
    #[error("a note tag contains a control character")]
    ControlCharacterInTag,
    /// The note being edited is not in the book.
    #[error("the runbook note {id} is not in this library any more; reload the list")]
    Unknown {
        /// The identifier that was asked for.
        id: NoteId,
    },
}

/// Why a custom note template cannot be created, updated, or loaded (R5).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoteTemplateProblem {
    /// A custom note template name is empty or only whitespace.
    #[error("a note template needs a name")]
    EmptyName,
    /// A custom note template name exceeds [`MAX_NOTE_TEMPLATE_NAME_CHARS`].
    #[error("the note template name is longer than {max} characters")]
    NameTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A custom note template name contains a control character.
    #[error("the note template name contains a control character")]
    ControlCharacterInName,
    /// Too many custom note templates were saved in one library.
    #[error("at most {max} custom note templates can be saved")]
    TooManyTemplates {
        /// The limit that applies.
        max: usize,
    },
    /// The custom note template being edited is not in the book.
    #[error("the note template \"{id}\" does not exist")]
    Unknown {
        /// The missing template identifier.
        id: String,
    },
    /// The template's title skeleton, tags, or body violated standard note limits.
    #[error("{0}")]
    InvalidContent(#[from] NoteProblem),
}

/// Which target a Runbook note belongs to (R2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NoteScope {
    /// Visible across all sessions and in the standalone Runbook notes view.
    #[default]
    Global,
    /// Bound to one saved host or connection by stable [`HostId`].
    Host {
        /// The saved host or connection this note belongs to.
        host_id: HostId,
    },
    /// Bound to one host group path.
    Group {
        /// The group path this note belongs to.
        group_path: GroupPath,
    },
}

impl NoteScope {
    /// Whether this note is globally scoped.
    #[must_use]
    pub fn is_global(&self) -> bool {
        matches!(self, Self::Global)
    }

    /// The bound host identifier, when host-scoped.
    #[must_use]
    pub fn host_id(&self) -> Option<HostId> {
        match self {
            Self::Host { host_id } => Some(*host_id),
            Self::Global | Self::Group { .. } => None,
        }
    }

    /// The bound group path, when group-scoped.
    #[must_use]
    pub fn group_path(&self) -> Option<&GroupPath> {
        match self {
            Self::Group { group_path } => Some(group_path),
            Self::Global | Self::Host { .. } => None,
        }
    }

    /// Whether this scope points at a host or group that no longer exists (R2).
    ///
    /// A dangling note keeps its content intact so the user can inspect it and
    /// rebind it to another host, group or global scope.
    #[must_use]
    pub fn is_dangling(
        &self,
        host_exists: impl Fn(HostId) -> bool,
        group_exists: impl Fn(&GroupPath) -> bool,
    ) -> bool {
        match self {
            Self::Global => false,
            Self::Host { host_id } => !host_exists(*host_id),
            Self::Group { group_path } => !group_exists(group_path),
        }
    }

    /// Convenience form of [`Self::is_dangling`] checking against a host-id slice
    /// and a [`GroupBook`].
    #[must_use]
    pub fn is_dangling_in(&self, host_ids: &[HostId], groups: &GroupBook) -> bool {
        self.is_dangling(|id| host_ids.contains(&id), |path| groups.contains(path))
    }
}

/// One fenced command/code block extracted from a Markdown note body (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteCodeBlock {
    /// Optional language info token from the opening fence (e.g. `bash`, `sh`, `sql`).
    pub language: Option<String>,
    /// The normalized command/code text inside the fenced block (`\n` line endings).
    pub code: String,
    /// Zero-based position of this block within the note.
    pub index: usize,
}

impl NoteCodeBlock {
    /// Whether the block spans multiple lines (triggers terminal confirmation on insert).
    #[must_use]
    pub fn is_multiline(&self) -> bool {
        self.code.contains(['\n', '\r'])
    }

    /// How many lines the block has, counting at least one.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.code.lines().count().max(1)
    }
}

/// Extracts non-empty fenced Markdown code blocks (`` ``` `` or `~~~`) in order (R3).
///
/// Follows CommonMark fence rules: up to 3 leading spaces, fence length >= 3,
/// closing fence uses the same character and at least the opening length, and
/// `\r\n` line endings are normalized to `\n`. Empty or whitespace-only code
/// blocks are skipped so UI callers never offer a blank insert/run button.
#[must_use]
pub fn extract_code_blocks(markdown: &str) -> Vec<NoteCodeBlock> {
    let mut blocks = Vec::new();
    let mut open: Option<(char, usize, Option<String>, Vec<String>)> = None;

    for raw_line in markdown.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((fence_char, fence_len, _, ref mut lines)) = open {
            if is_closing_fence(line, fence_char, fence_len) {
                let (_, _, language, collected) = open.take().expect("fence was open");
                let code = collected.join("\n");
                if !code.trim().is_empty() {
                    let index = blocks.len();
                    blocks.push(NoteCodeBlock {
                        language,
                        code,
                        index,
                    });
                }
            } else {
                lines.push(line.to_owned());
            }
        } else if let Some((fence_char, fence_len, language)) = parse_opening_fence(line) {
            open = Some((fence_char, fence_len, language, Vec::new()));
        }
    }

    // Per CommonMark, an unclosed fence extends to the end of the document.
    if let Some((_, _, language, collected)) = open {
        let code = collected.join("\n");
        if !code.trim().is_empty() {
            let index = blocks.len();
            blocks.push(NoteCodeBlock {
                language,
                code,
                index,
            });
        }
    }

    blocks
}

pub(crate) fn strip_up_to_three_spaces(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < 3 && i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }
    &line[i..]
}

pub(crate) fn parse_opening_fence(line: &str) -> Option<(char, usize, Option<String>)> {
    let rest = strip_up_to_three_spaces(line);
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let fence_len = rest.chars().take_while(|&ch| ch == first).count();
    if fence_len < 3 {
        return None;
    }
    let info = rest[fence_len..].trim();
    // CommonMark: backtick info strings cannot contain backticks.
    if first == '`' && info.contains('`') {
        return None;
    }
    let language = info
        .split_whitespace()
        .next()
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    Some((first, fence_len, language))
}

pub(crate) fn is_closing_fence(line: &str, fence_char: char, min_len: usize) -> bool {
    let rest = strip_up_to_three_spaces(line);
    let count = rest.chars().take_while(|&ch| ch == fence_char).count();
    count >= min_len && rest[count..].trim().is_empty()
}

/// Checks a note title.
///
/// # Errors
///
/// Returns [`NoteProblem::EmptyTitle`], [`NoteProblem::ControlCharacterInTitle`],
/// or [`NoteProblem::TitleTooLong`].
pub fn check_title(title: &str) -> Result<(), NoteProblem> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(NoteProblem::EmptyTitle);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(NoteProblem::ControlCharacterInTitle);
    }
    if trimmed.chars().count() > MAX_NOTE_TITLE_CHARS {
        return Err(NoteProblem::TitleTooLong {
            max: MAX_NOTE_TITLE_CHARS,
        });
    }
    Ok(())
}

/// Checks a note Markdown body.
///
/// # Errors
///
/// Returns [`NoteProblem::BodyTooLong`] when the body exceeds [`MAX_NOTE_BODY_CHARS`].
pub fn check_body(body: &str) -> Result<(), NoteProblem> {
    if body.chars().count() > MAX_NOTE_BODY_CHARS {
        return Err(NoteProblem::BodyTooLong {
            max: MAX_NOTE_BODY_CHARS,
        });
    }
    Ok(())
}

/// Checks a single tag.
///
/// # Errors
///
/// Returns [`NoteProblem::EmptyTag`], [`NoteProblem::ControlCharacterInTag`],
/// or [`NoteProblem::TagTooLong`].
pub fn check_tag(tag: &str) -> Result<(), NoteProblem> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return Err(NoteProblem::EmptyTag);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(NoteProblem::ControlCharacterInTag);
    }
    if trimmed.chars().count() > MAX_NOTE_TAG_CHARS {
        return Err(NoteProblem::TagTooLong {
            max: MAX_NOTE_TAG_CHARS,
        });
    }
    Ok(())
}

fn normalize_tags(tags: impl IntoIterator<Item = String>) -> Result<Vec<String>, NoteProblem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        check_tag(&raw)?;
        let trimmed = raw.trim().to_owned();
        if seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed);
            if out.len() > MAX_NOTE_TAGS {
                return Err(NoteProblem::TooManyTags { max: MAX_NOTE_TAGS });
            }
        }
    }
    Ok(out)
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Finds the byte offset of the checkbox status character (`' '`, `'x'`, or `'X'`)
/// inside a GFM task list line, returning `(byte_offset, is_checked)`.
///
/// Matches optional leading indentation, a bullet (`-`, `*`, `+`) or ordered
/// (`1.`, `1)`) list marker followed by horizontal whitespace, then `[ ]`, `[x]`,
/// or `[X]` followed by horizontal whitespace or end-of-line.
pub(crate) fn find_task_checkbox_byte_offset(line: &str) -> Option<(usize, bool)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let rest = &line[i..];
    let first = rest.as_bytes().first().copied()?;
    let after_marker = if matches!(first, b'-' | b'*' | b'+') {
        i + 1
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return None;
        }
        let delim = *rest.as_bytes().get(digits)?;
        if delim != b'.' && delim != b')' {
            return None;
        }
        i + digits + 1
    };
    if !matches!(bytes.get(after_marker), Some(b' ' | b'\t')) {
        return None;
    }
    let mut box_start = after_marker;
    while box_start < bytes.len() && matches!(bytes[box_start], b' ' | b'\t') {
        box_start += 1;
    }
    if bytes.get(box_start) != Some(&b'[') || bytes.get(box_start + 2) != Some(&b']') {
        return None;
    }
    let checked = match bytes.get(box_start + 1).copied()? {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    // GFM requires whitespace or end-of-line after `]`.
    if !matches!(bytes.get(box_start + 3), None | Some(b' ' | b'\t')) {
        return None;
    }
    Some((box_start + 1, checked))
}

/// Flips the Markdown task checkbox (`- [ ]` <-> `- [x]`) on 0-based `line_index`.
///
/// Preserves all other lines, indentation, markers, and `\r\n` vs `\n` line endings.
/// Returns `None` if `line_index` is out of range, lies inside a fenced code block,
/// or is not a task list item.
#[must_use]
pub fn toggle_markdown_task_line(body: &str, line_index: usize) -> Option<String> {
    let mut open_fence: Option<(char, usize)> = None;
    let mut offset = 0usize;

    for (idx, segment) in body.split_inclusive('\n').enumerate() {
        let content = segment
            .strip_suffix('\n')
            .unwrap_or(segment)
            .strip_suffix('\r')
            .unwrap_or_else(|| segment.strip_suffix('\n').unwrap_or(segment));

        let in_fence = if let Some((fence_char, fence_len)) = open_fence {
            if is_closing_fence(content, fence_char, fence_len) {
                open_fence = None;
            }
            true
        } else if let Some((fence_char, fence_len, _)) = parse_opening_fence(content) {
            open_fence = Some((fence_char, fence_len));
            true
        } else {
            false
        };

        if idx == line_index {
            if in_fence {
                return None;
            }
            let (rel_offset, checked) = find_task_checkbox_byte_offset(content)?;
            let abs_offset = offset + rel_offset;
            let replacement = if checked { ' ' } else { 'x' };
            let mut updated = String::with_capacity(body.len());
            updated.push_str(&body[..abs_offset]);
            updated.push(replacement);
            updated.push_str(&body[abs_offset + 1..]);
            return Some(updated);
        }

        offset += segment.len();
    }

    None
}

/// Counts `(completed, total)` GFM task list items in `body`, ignoring fenced code blocks.
#[must_use]
pub fn count_markdown_tasks(body: &str) -> (usize, usize) {
    let mut open_fence: Option<(char, usize)> = None;
    let mut completed = 0usize;
    let mut total = 0usize;

    for raw_line in body.split('\n') {
        let content = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let in_fence = if let Some((fence_char, fence_len)) = open_fence {
            if is_closing_fence(content, fence_char, fence_len) {
                open_fence = None;
            }
            true
        } else if let Some((fence_char, fence_len, _)) = parse_opening_fence(content) {
            open_fence = Some((fence_char, fence_len));
            true
        } else {
            false
        };
        if !in_fence && let Some((_, checked)) = find_task_checkbox_byte_offset(content) {
            total += 1;
            if checked {
                completed += 1;
            }
        }
    }

    (completed, total)
}

/// Unchecks every checked GFM task list item (`[x]` / `[X]` -> `[ ]`) in `body`,
/// preserving all other text, indentation, markers, fenced code blocks, and line endings.
///
/// Returns `None` when `body` contains no checked task items.
#[must_use]
pub fn reset_markdown_tasks(body: &str) -> Option<String> {
    let mut open_fence: Option<(char, usize)> = None;
    let mut out = String::with_capacity(body.len());
    let mut changed = false;

    for segment in body.split_inclusive('\n') {
        let without_lf = segment.strip_suffix('\n').unwrap_or(segment);
        let content = without_lf.strip_suffix('\r').unwrap_or(without_lf);

        let in_fence = if let Some((fence_char, fence_len)) = open_fence {
            if is_closing_fence(content, fence_char, fence_len) {
                open_fence = None;
            }
            true
        } else if let Some((fence_char, fence_len, _)) = parse_opening_fence(content) {
            open_fence = Some((fence_char, fence_len));
            true
        } else {
            false
        };

        if !in_fence && let Some((rel_offset, true)) = find_task_checkbox_byte_offset(content) {
            out.push_str(&segment[..rel_offset]);
            out.push(' ');
            out.push_str(&segment[rel_offset + 1..]);
            changed = true;
        } else {
            out.push_str(segment);
        }
    }

    changed.then_some(out)
}

/// One parsed `{{name}}` or `{{name:default}}` template placeholder in a code block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateVarSpec {
    /// Variable identifier matching `[A-Za-z0-9_-]+`.
    pub name: String,
    /// Optional default value after `:`, when specified (`{{name:default}}`).
    pub default: Option<String>,
}

fn is_template_var_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// Parses a `{{name}}` or `{{name:default}}` placeholder starting at `start`
/// (`&code[start..]` starts with `{{`), tolerating horizontal whitespace around
/// the name and default, returning `(name, default, end_offset)`.
fn parse_template_var_spec(code: &str, start: usize) -> Option<(&str, Option<&str>, usize)> {
    let bytes = code.as_bytes();
    if bytes.get(start) != Some(&b'{') || bytes.get(start + 1) != Some(&b'{') {
        return None;
    }
    let mut cursor = start + 2;
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    let name_start = cursor;
    while cursor < bytes.len() && is_template_var_byte(bytes[cursor]) {
        cursor += 1;
    }
    if cursor == name_start {
        return None;
    }
    let name = &code[name_start..cursor];
    while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'}') && bytes.get(cursor + 1) == Some(&b'}') {
        return Some((name, None, cursor + 2));
    }
    if bytes.get(cursor) == Some(&b':') {
        let default_start = cursor + 1;
        let mut end = default_start;
        while end + 1 < bytes.len() {
            if bytes[end] == b'\n' || bytes[end] == b'\r' {
                return None;
            }
            if bytes[end] == b'}' && bytes[end + 1] == b'}' {
                return Some((name, Some(code[default_start..end].trim()), end + 2));
            }
            end += 1;
        }
    }
    None
}

/// Extracts unique `{{var}}` and `{{var:default}}` placeholders from `code` in
/// first-appearance order.
///
/// Variable names match `[A-Za-z0-9_-]+`, optional horizontal whitespace inside
/// `{{ var }}` is accepted, and `\{{` escapes a literal `{{` so Go/Docker/Jinja
/// templates are never treated as placeholders. When the same variable appears
/// multiple times, the first non-empty default value is kept.
#[must_use]
pub fn extract_template_var_specs(code: &str) -> Vec<TemplateVarSpec> {
    let mut specs: Vec<TemplateVarSpec> = Vec::new();
    let mut indices: HashMap<&str, usize> = HashMap::new();
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'{') && bytes.get(i + 2) == Some(&b'{') {
            i += 3;
            continue;
        }
        if bytes[i] == b'{'
            && bytes.get(i + 1) == Some(&b'{')
            && let Some((name, default, end)) = parse_template_var_spec(code, i)
        {
            let default_owned = default.map(str::to_owned);
            if let Some(&existing_idx) = indices.get(name) {
                if specs[existing_idx]
                    .default
                    .as_deref()
                    .is_none_or(str::is_empty)
                    && default_owned.as_deref().is_some_and(|d| !d.is_empty())
                {
                    specs[existing_idx].default = default_owned;
                }
            } else {
                indices.insert(name, specs.len());
                specs.push(TemplateVarSpec {
                    name: name.to_owned(),
                    default: default_owned,
                });
            }
            i = end;
            continue;
        }
        i += 1;
    }
    specs
}

/// Extracts unique `{{var}}` / `{{var:default}}` placeholder names from `code` in
/// first-appearance order.
///
/// Variable names match `[A-Za-z0-9_-]+`, whitespace around the name is tolerated,
/// and `\{{` escapes a literal `{{`.
#[must_use]
pub fn extract_template_vars(code: &str) -> Vec<String> {
    extract_template_var_specs(code)
        .into_iter()
        .map(|spec| spec.name)
        .collect()
}

/// Performs single-pass literal substitution of `{{var}}` and `{{var:default}}`
/// placeholders in `code`, unescaping `\{{` into a literal `{{`.
///
/// Placeholders present in `values` are replaced with their literal value without
/// re-scanning the substituted text; placeholders absent from `values` are left intact.
#[must_use]
pub fn substitute_template_vars(code: &str, values: &HashMap<String, String>) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'{') && bytes.get(i + 2) == Some(&b'{') {
            out.push_str(&code[last..i]);
            out.push_str("{{");
            i += 3;
            last = i;
            continue;
        }
        if bytes[i] == b'{'
            && bytes.get(i + 1) == Some(&b'{')
            && let Some((name, _default, end)) = parse_template_var_spec(code, i)
        {
            if let Some(value) = values.get(name) {
                out.push_str(&code[last..i]);
                out.push_str(value);
                last = end;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&code[last..]);
    out
}

/// Heuristic check for destructive or high-impact shell/SQL commands so runbook
/// and AI code cards can surface a subtle caution badge before confirmation.
#[must_use]
pub fn is_risky_shell_command(code: &str) -> bool {
    for raw_line in code.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("--") {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let tokens: Vec<&str> = lower.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        // Check `rm` with recursive + force flags (`-rf`, `-fr`, `-r -f`, `--recursive`).
        if tokens.contains(&"rm")
            && (tokens
                .iter()
                .any(|t| t.starts_with('-') && t.contains('r') && t.contains('f'))
                || (tokens.iter().any(|t| *t == "-r" || *t == "--recursive")
                    && tokens.iter().any(|t| *t == "-f" || *t == "--force")))
        {
            return true;
        }
        // Destructive disk / system / firewall / permission / database operations.
        const PATTERNS: &[&str] = &[
            "mkfs",
            "dd if=",
            "wipefs",
            "fdisk ",
            "parted ",
            "> /dev/sd",
            "> /dev/nvme",
            "> /dev/disk",
            "chmod -r 777",
            "chmod -r 000",
            ":(){",
            "iptables -f",
            "nft flush ruleset",
            "drop database",
            "drop table",
            "truncate table",
            "kubectl delete ",
            "helm uninstall ",
            "terraform destroy",
        ];
        if PATTERNS.iter().any(|pat| lower.contains(pat)) {
            return true;
        }
        if tokens.iter().any(|t| {
            matches!(
                *t,
                "reboot" | "shutdown" | "poweroff" | "halt" | "init" | "telinit"
            )
        }) && (tokens.contains(&"reboot")
            || tokens.contains(&"shutdown")
            || tokens.contains(&"poweroff")
            || tokens.contains(&"halt")
            || lower.contains("init 0")
            || lower.contains("init 6")
            || lower.contains("telinit 0")
            || lower.contains("telinit 6"))
        {
            return true;
        }
    }
    false
}

/// Result of parsing an imported Markdown document with optional YAML frontmatter
/// (`title`, `tags`, `scope`, `pinned`) (R5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedMarkdownNote {
    /// Extracted or fallback title, clamped to [`MAX_NOTE_TITLE_CHARS`].
    pub title: String,
    /// Deduplicated, sanitized tags from YAML frontmatter.
    pub tags: Vec<String>,
    /// Parsed `scope` from YAML frontmatter (`global`, `host:<uuid>`, or `group:<path>`), if present and valid.
    pub scope: Option<NoteScope>,
    /// Parsed `pinned` boolean from YAML frontmatter, if present.
    pub pinned: Option<bool>,
    /// Markdown body without the frontmatter block, clamped to [`MAX_NOTE_BODY_CHARS`].
    pub body: String,
}

fn format_yaml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unescape_yaml_double_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let mut hex = String::with_capacity(4);
                for _ in 0..4 {
                    if let Some(h) = chars.next() {
                        hex.push(h);
                    }
                }
                if let Ok(code) = u32::from_str_radix(&hex, 16)
                    && let Some(decoded) = char::from_u32(code)
                {
                    out.push(decoded);
                } else {
                    out.push_str("\\u");
                    out.push_str(&hex);
                }
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        return unescape_yaml_double_quoted(&trimmed[1..trimmed.len() - 1]);
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    trimmed.to_owned()
}

fn parse_yaml_flow_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('"') => {
                current.push(ch);
                if ch == '\\' {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                current.push(ch);
                if ch == '\'' {
                    if chars.peek() == Some(&'\'') {
                        if let Some(escaped) = chars.next() {
                            current.push(escaped);
                        }
                    } else {
                        quote = None;
                    }
                }
            }
            Some(_) => unreachable!(),
            None => match ch {
                '"' | '\'' if current.trim().is_empty() => {
                    quote = Some(ch);
                    current.push(ch);
                }
                ',' => {
                    let parsed = parse_yaml_scalar(&current);
                    if !parsed.trim().is_empty() {
                        items.push(parsed);
                    }
                    current.clear();
                }
                _ => current.push(ch),
            },
        }
    }
    let parsed = parse_yaml_scalar(&current);
    if !parsed.trim().is_empty() {
        items.push(parsed);
    }
    items
}

fn parse_frontmatter_scope(raw: &str) -> Option<NoteScope> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("global") {
        return Some(NoteScope::Global);
    }
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let rest = rest.trim();
        if prefix.eq_ignore_ascii_case("host") {
            let uuid = Uuid::parse_str(rest).ok()?;
            return Some(NoteScope::Host {
                host_id: HostId::from_uuid(uuid),
            });
        }
        if prefix.eq_ignore_ascii_case("group") {
            let group_path = GroupPath::parse(rest).ok()?;
            return Some(NoteScope::Group { group_path });
        }
    }
    None
}

/// Formats note metadata and body as Markdown with lossless YAML frontmatter
/// (`title`, `tags`, `scope`, `pinned`) that round-trips cleanly through
/// [`parse_imported_markdown_full`].
#[must_use]
pub fn format_note_markdown_parts(
    title: &str,
    tags: &[String],
    scope: &NoteScope,
    pinned: bool,
    body: &str,
) -> String {
    let formatted_tags = tags
        .iter()
        .map(|tag| format_yaml_string(tag))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = String::with_capacity(body.len() + 128);
    out.push_str("---\n");
    out.push_str("title: ");
    out.push_str(&format_yaml_string(title));
    out.push('\n');
    out.push_str("tags: [");
    out.push_str(&formatted_tags);
    out.push_str("]\n");
    out.push_str("scope: ");
    out.push_str(&format_yaml_string(&scope.to_string()));
    out.push('\n');
    out.push_str("pinned: ");
    out.push_str(if pinned { "true" } else { "false" });
    out.push('\n');
    out.push_str("---\n");
    if !body.is_empty() {
        out.push('\n');
        out.push_str(body);
    }
    out
}

/// Formats a [`Note`] as Markdown with lossless YAML frontmatter.
#[must_use]
pub fn format_note_markdown(note: &Note) -> String {
    format_note_markdown_parts(
        note.title(),
        note.tags(),
        note.scope(),
        note.pinned(),
        note.body(),
    )
}

/// Parses an imported Markdown document into an [`ImportedMarkdownNote`],
/// recognising optional YAML frontmatter (`title`, `tags`, `scope`, `pinned`)
/// or a leading `# H1` heading, and falling back to `fallback_title`.
#[must_use]
pub fn parse_imported_markdown_full(fallback_title: &str, raw: &str) -> ImportedMarkdownNote {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut fm_title: Option<String> = None;
    let mut fm_tags: Vec<String> = Vec::new();
    let mut fm_scope: Option<NoteScope> = None;
    let mut fm_pinned: Option<bool> = None;
    let mut body = normalized.as_str();

    if let Some(after_open) = normalized
        .strip_prefix("---\n")
        .or_else(|| normalized.strip_prefix("--- \n"))
    {
        let fm_split = if let Some(rest_empty) = after_open.strip_prefix("---") {
            Some(("", rest_empty))
        } else {
            after_open
                .find("\n---")
                .map(|close_idx| (&after_open[..close_idx], &after_open[close_idx + 4..]))
        };
        if let Some((fm_block, rest_after)) = fm_split {
            let after_spaces = rest_after.trim_start_matches(' ');
            let valid_close = after_spaces.is_empty() || after_spaces.starts_with('\n');
            if valid_close {
                let mut in_tags_list = false;
                for line in fm_block.lines() {
                    let trimmed = line.trim();
                    if in_tags_list {
                        if let Some(item) = trimmed.strip_prefix("- ") {
                            let tag = parse_yaml_scalar(item);
                            if !tag.trim().is_empty() {
                                fm_tags.push(tag);
                            }
                            continue;
                        }
                        in_tags_list = false;
                    }
                    if let Some((key, val)) = trimmed.split_once(':') {
                        let key_lower = key.trim().to_ascii_lowercase();
                        let val_trim = val.trim();
                        match key_lower.as_str() {
                            "title" if !val_trim.is_empty() => {
                                let cleaned = parse_yaml_scalar(val_trim);
                                if !cleaned.trim().is_empty() {
                                    fm_title = Some(cleaned);
                                }
                            }
                            "tags" => {
                                if val_trim.is_empty() {
                                    in_tags_list = true;
                                } else {
                                    fm_tags.extend(parse_yaml_flow_list(val_trim));
                                }
                            }
                            "scope" if !val_trim.is_empty() => {
                                let cleaned = parse_yaml_scalar(val_trim);
                                fm_scope = parse_frontmatter_scope(&cleaned);
                            }
                            "pinned" if !val_trim.is_empty() => {
                                let cleaned = parse_yaml_scalar(val_trim);
                                if cleaned.eq_ignore_ascii_case("true") {
                                    fm_pinned = Some(true);
                                } else if cleaned.eq_ignore_ascii_case("false") {
                                    fm_pinned = Some(false);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let after_close_newline = after_spaces.strip_prefix('\n').unwrap_or(after_spaces);
                body = after_close_newline
                    .strip_prefix('\n')
                    .unwrap_or(after_close_newline);
            }
        }
    }

    // If no frontmatter title, extract a leading `# Heading` line.
    if fm_title.is_none() {
        let trimmed_body = body.trim_start_matches('\n');
        if let Some(first_line) = trimmed_body.lines().next()
            && let Some(heading) = first_line.trim_start().strip_prefix("# ")
        {
            let cleaned = heading.trim().trim_end_matches('#').trim();
            if !cleaned.is_empty() {
                fm_title = Some(cleaned.to_owned());
                if let Some(newline_pos) = trimmed_body.find('\n') {
                    body = trimmed_body[newline_pos + 1..].trim_start_matches('\n');
                } else {
                    body = "";
                }
            }
        }
    }

    let raw_title = fm_title
        .as_deref()
        .unwrap_or(fallback_title)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let title_trimmed = raw_title.trim();
    let title: String = if title_trimmed.is_empty() {
        "Imported note".to_owned()
    } else {
        title_trimmed.chars().take(MAX_NOTE_TITLE_CHARS).collect()
    };

    let mut clean_tags = Vec::new();
    let mut seen = HashSet::new();
    for tag in fm_tags {
        let cleaned: String = tag.chars().filter(|c| !c.is_control()).collect();
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clamped: String = trimmed.chars().take(MAX_NOTE_TAG_CHARS).collect();
        if seen.insert(clamped.to_ascii_lowercase()) {
            clean_tags.push(clamped);
            if clean_tags.len() >= MAX_NOTE_TAGS {
                break;
            }
        }
    }

    let body_clamped: String = if body.chars().count() > MAX_NOTE_BODY_CHARS {
        body.chars().take(MAX_NOTE_BODY_CHARS).collect()
    } else {
        body.to_owned()
    };

    ImportedMarkdownNote {
        title,
        tags: clean_tags,
        scope: fm_scope,
        pinned: fm_pinned,
        body: body_clamped,
    }
}

/// Parses an imported Markdown document into `(title, tags, body)`, recognising
/// optional YAML frontmatter (`title:` and `tags:`) or a leading `# H1`
/// heading, and falling back to `fallback_title`.
#[must_use]
pub fn parse_imported_markdown(fallback_title: &str, raw: &str) -> (String, Vec<String>, String) {
    let parsed = parse_imported_markdown_full(fallback_title, raw);
    (parsed.title, parsed.tags, parsed.body)
}

/// One saved Runbook note (R2, R3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    id: NoteId,
    title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(default)]
    scope: NoteScope,
    #[serde(default)]
    body: String,
    #[serde(default)]
    updated_unix: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pinned: bool,
}

impl Note {
    /// Creates a new validated note with a fresh identifier.
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem`] if the title, tags or body fail validation.
    pub fn new(
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
        updated_unix: u64,
    ) -> Result<Self, NoteProblem> {
        let title = title.into();
        let body = body.into();
        check_title(&title)?;
        check_body(&body)?;
        let tags = normalize_tags(tags)?;
        Ok(Self {
            id: NoteId::new(),
            title: title.trim().to_owned(),
            tags,
            scope,
            body,
            updated_unix,
            pinned: false,
        })
    }

    /// Stable identifier of this note.
    #[must_use]
    pub fn id(&self) -> NoteId {
        self.id
    }

    /// Note title shown in lists and search results.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Optional tags/categories.
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Global, host, or group association.
    #[must_use]
    pub fn scope(&self) -> &NoteScope {
        &self.scope
    }

    /// Markdown note body.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }

    /// Last modification timestamp in seconds since the Unix epoch.
    #[must_use]
    pub fn updated_unix(&self) -> u64 {
        self.updated_unix
    }

    /// Whether this note is pinned to the top of note lists (R6).
    #[must_use]
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Extracts fenced command/code blocks from the Markdown body.
    #[must_use]
    pub fn code_blocks(&self) -> Vec<NoteCodeBlock> {
        extract_code_blocks(&self.body)
    }

    /// Whether this note carries `tag` (case-insensitive).
    #[must_use]
    pub fn has_tag(&self, tag: &str) -> bool {
        let needle = tag.trim().to_lowercase();
        !needle.is_empty() && self.tags.iter().any(|t| t.to_lowercase() == needle)
    }

    /// Whether this note matches a free-text search query (case-insensitive)
    /// across title, body, tags, and bound group path.
    #[must_use]
    pub fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        self.title.to_lowercase().contains(&needle)
            || self.body.to_lowercase().contains(&needle)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&needle))
            || self
                .scope
                .group_path()
                .is_some_and(|path| path.to_canonical().to_lowercase().contains(&needle))
    }

    /// Whether this note's scope points at a deleted host or group.
    #[must_use]
    pub fn is_dangling(
        &self,
        host_exists: impl Fn(HostId) -> bool,
        group_exists: impl Fn(&GroupPath) -> bool,
    ) -> bool {
        self.scope.is_dangling(host_exists, group_exists)
    }
}

/// Relevance rank for sorting notes beside a live session (R2):
/// host notes first, then group/ancestor-group notes, then global notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SessionRelevance {
    Host = 0,
    Group = 1,
    Global = 2,
}

/// A user-defined reusable note template synced inside `notes.json` (R5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteTemplate {
    /// Stable unique identifier used for three-way sync merge.
    pub id: String,
    /// Display name shown in the template picker.
    pub name: String,
    /// Optional title skeleton inserted when applying this template.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title_template: String,
    /// Default tags attached when applying this template.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Markdown body inserted when applying this template.
    #[serde(default)]
    pub body: String,
}

/// Checks a custom note template name.
///
/// # Errors
///
/// Returns [`NoteTemplateProblem`] on blank, control characters, or excessive length.
pub fn check_template_name(name: &str) -> Result<(), NoteTemplateProblem> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NoteTemplateProblem::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(NoteTemplateProblem::ControlCharacterInName);
    }
    if trimmed.chars().count() > MAX_NOTE_TEMPLATE_NAME_CHARS {
        return Err(NoteTemplateProblem::NameTooLong {
            max: MAX_NOTE_TEMPLATE_NAME_CHARS,
        });
    }
    Ok(())
}

fn check_optional_title_template(title_template: &str) -> Result<String, NoteProblem> {
    let trimmed = title_template.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(char::is_control) {
        return Err(NoteProblem::ControlCharacterInTitle);
    }
    if trimmed.chars().count() > MAX_NOTE_TITLE_CHARS {
        return Err(NoteProblem::TitleTooLong {
            max: MAX_NOTE_TITLE_CHARS,
        });
    }
    Ok(trimmed.to_owned())
}

/// A versioned library of Runbook notes (`notes.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteBook {
    version: u32,
    #[serde(default)]
    notes: Vec<Note>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    templates: Vec<NoteTemplate>,
}

impl Default for NoteBook {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for NoteScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Global => formatter.write_str("global"),
            Self::Host { host_id } => write!(formatter, "host:{host_id}"),
            Self::Group { group_path } => write!(formatter, "group:{group_path}"),
        }
    }
}

impl NoteBook {
    /// An empty library at the current format version.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: NOTES_FORMAT_VERSION,
            notes: Vec::new(),
            templates: Vec::new(),
        }
    }

    /// Format version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every note, in stored order.
    #[must_use]
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    /// Number of saved notes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.notes.len()
    }

    /// Whether the library holds no notes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    /// Whether the library holds neither notes nor custom templates.
    #[must_use]
    pub fn is_completely_empty(&self) -> bool {
        self.notes.is_empty() && self.templates.is_empty()
    }

    /// Every saved custom note template, in stored order.
    #[must_use]
    pub fn templates(&self) -> &[NoteTemplate] {
        &self.templates
    }

    /// Looks up one custom note template by id.
    #[must_use]
    pub fn get_template(&self, id: &str) -> Option<&NoteTemplate> {
        self.templates.iter().find(|tpl| tpl.id == id)
    }

    /// Creates a new custom note template and returns its stable id.
    ///
    /// # Errors
    ///
    /// Returns [`NoteTemplateProblem`] if validation fails or [`MAX_NOTE_TEMPLATES`] is exceeded.
    pub fn create_template(
        &mut self,
        name: impl Into<String>,
        title_template: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        body: impl Into<String>,
    ) -> Result<String, NoteTemplateProblem> {
        if self.templates.len() >= MAX_NOTE_TEMPLATES {
            return Err(NoteTemplateProblem::TooManyTemplates {
                max: MAX_NOTE_TEMPLATES,
            });
        }
        let name = name.into();
        let title_template = title_template.into();
        let body = body.into();
        check_template_name(&name)?;
        let title_template = check_optional_title_template(&title_template)?;
        check_body(&body)?;
        let tags = normalize_tags(tags)?;
        let id = Uuid::new_v4().to_string();
        self.templates.push(NoteTemplate {
            id: id.clone(),
            name: name.trim().to_owned(),
            title_template,
            tags,
            body,
        });
        Ok(id)
    }

    /// Updates an existing custom note template in place.
    ///
    /// # Errors
    ///
    /// Returns [`NoteTemplateProblem`] if `id` is missing or any field fails validation.
    pub fn update_template(
        &mut self,
        id: &str,
        name: impl Into<String>,
        title_template: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        body: impl Into<String>,
    ) -> Result<(), NoteTemplateProblem> {
        let name = name.into();
        let title_template = title_template.into();
        let body = body.into();
        check_template_name(&name)?;
        let title_template = check_optional_title_template(&title_template)?;
        check_body(&body)?;
        let tags = normalize_tags(tags)?;
        let Some(existing) = self.templates.iter_mut().find(|tpl| tpl.id == id) else {
            return Err(NoteTemplateProblem::Unknown { id: id.to_owned() });
        };
        existing.name = name.trim().to_owned();
        existing.title_template = title_template;
        existing.tags = tags;
        existing.body = body;
        Ok(())
    }

    /// Removes a custom note template by id.
    pub fn remove_template(&mut self, id: &str) -> Option<NoteTemplate> {
        let index = self.templates.iter().position(|tpl| tpl.id == id)?;
        Some(self.templates.remove(index))
    }

    /// Looks up one note by id.
    #[must_use]
    pub fn get(&self, id: NoteId) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }

    /// Adds a new note and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem`] if validation fails.
    pub fn create(
        &mut self,
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
        updated_unix: u64,
    ) -> Result<NoteId, NoteProblem> {
        let note = Note::new(title, tags, scope, body, updated_unix)?;
        let id = note.id;
        self.notes.push(note);
        Ok(id)
    }

    /// Updates an existing note in place, keeping its stable id.
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem`] if validation fails or `id` is missing.
    pub fn update(
        &mut self,
        id: NoteId,
        title: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        scope: NoteScope,
        body: impl Into<String>,
        updated_unix: u64,
    ) -> Result<(), NoteProblem> {
        let title = title.into();
        let body = body.into();
        check_title(&title)?;
        check_body(&body)?;
        let tags = normalize_tags(tags)?;
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        note.title = title.trim().to_owned();
        note.tags = tags;
        note.scope = scope;
        note.body = body;
        note.updated_unix = updated_unix;
        Ok(())
    }

    /// Appends Markdown text to an existing note body (R3, R8).
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] or [`NoteProblem::BodyTooLong`].
    pub fn append_body(
        &mut self,
        id: NoteId,
        addition: &str,
        updated_unix: u64,
    ) -> Result<(), NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        let combined = if note.body.trim().is_empty() {
            addition.to_owned()
        } else if addition.is_empty() {
            note.body.clone()
        } else if note.body.ends_with("\n\n") {
            format!("{}{addition}", note.body)
        } else if note.body.ends_with('\n') {
            format!("{}\n{addition}", note.body)
        } else {
            format!("{}\n\n{addition}", note.body)
        };
        check_body(&combined)?;
        note.body = combined;
        note.updated_unix = updated_unix;
        Ok(())
    }

    /// Rebinds a note (for example a dangling note whose host/group was deleted)
    /// to a new scope without altering its title, tags, or body (R2).
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] when `id` is missing.
    pub fn rebind_scope(
        &mut self,
        id: NoteId,
        scope: NoteScope,
        updated_unix: u64,
    ) -> Result<(), NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        note.scope = scope;
        note.updated_unix = updated_unix;
        Ok(())
    }

    /// Sets whether a note is pinned to the top of lists (R6).
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] when `id` is missing.
    pub fn set_pinned(
        &mut self,
        id: NoteId,
        pinned: bool,
        updated_unix: u64,
    ) -> Result<(), NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        note.pinned = pinned;
        note.updated_unix = updated_unix;
        Ok(())
    }

    /// Flips a note's pinned state, returning the new value (R6).
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] when `id` is missing.
    pub fn toggle_pinned(&mut self, id: NoteId, updated_unix: u64) -> Result<bool, NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        note.pinned = !note.pinned;
        note.updated_unix = updated_unix;
        Ok(note.pinned)
    }

    /// Flips the Markdown task checkbox on `line_index` inside note `id`, returning
    /// `Ok(true)` when toggled or `Ok(false)` when that line is not a task item (R6).
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] when `id` is missing or
    /// [`NoteProblem::BodyTooLong`] if the updated body would exceed the limit.
    pub fn toggle_task_line(
        &mut self,
        id: NoteId,
        line_index: usize,
        updated_unix: u64,
    ) -> Result<bool, NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        let Some(updated) = toggle_markdown_task_line(&note.body, line_index) else {
            return Ok(false);
        };
        check_body(&updated)?;
        note.body = updated;
        note.updated_unix = updated_unix;
        Ok(true)
    }

    /// Resets every checked GFM task list item inside note `id` back to unchecked,
    /// returning `Ok(true)` when at least one checkbox changed.
    ///
    /// # Errors
    ///
    /// Returns [`NoteProblem::Unknown`] when `id` is missing.
    pub fn reset_tasks(&mut self, id: NoteId, updated_unix: u64) -> Result<bool, NoteProblem> {
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else {
            return Err(NoteProblem::Unknown { id });
        };
        let Some(updated) = reset_markdown_tasks(&note.body) else {
            return Ok(false);
        };
        note.body = updated;
        note.updated_unix = updated_unix;
        Ok(true)
    }

    /// Updates group-scoped notes whose group path is `from` or lies under `from`
    /// when a group is renamed or moved (R2). Returns how many notes were updated.
    pub fn rename_group(&mut self, from: &GroupPath, to: &GroupPath, updated_unix: u64) -> usize {
        let mut updated = 0;
        for note in &mut self.notes {
            if let NoteScope::Group { group_path } = &note.scope
                && let Some(rebased) = group_path.rebase(from, to)
            {
                note.scope = NoteScope::Group {
                    group_path: rebased,
                };
                note.updated_unix = updated_unix;
                updated += 1;
            }
        }
        updated
    }

    /// Removes one note, returning what was removed.
    pub fn remove(&mut self, id: NoteId) -> Option<Note> {
        let index = self.notes.iter().position(|note| note.id == id)?;
        Some(self.notes.remove(index))
    }

    /// Filters notes by optional free-text query, optional tag, and optional scope.
    #[must_use]
    pub fn search(
        &self,
        query: &str,
        tag: Option<&str>,
        scope_filter: Option<&NoteScope>,
    ) -> Vec<&Note> {
        self.notes
            .iter()
            .filter(|note| note.matches_query(query))
            .filter(|note| tag.is_none_or(|t| note.has_tag(t)))
            .filter(|note| scope_filter.is_none_or(|scope| note.scope() == scope))
            .collect()
    }

    /// Returns notes relevant to an active session, ordered by relevance:
    /// notes bound to `host_id` first, then notes bound to `group_path` (or its
    /// ancestor groups), then global notes (R2).
    #[must_use]
    pub fn for_session(
        &self,
        host_id: Option<HostId>,
        group_path: Option<&GroupPath>,
    ) -> Vec<&Note> {
        let mut ranked: Vec<(SessionRelevance, usize, &Note)> = self
            .notes
            .iter()
            .enumerate()
            .filter_map(|(index, note)| {
                let rank = match note.scope() {
                    NoteScope::Host { host_id: note_host }
                        if host_id.is_some_and(|h| h == *note_host) =>
                    {
                        SessionRelevance::Host
                    }
                    NoteScope::Group {
                        group_path: note_group,
                    } if group_path.is_some_and(|g| g.starts_with(note_group)) => {
                        SessionRelevance::Group
                    }
                    NoteScope::Global => SessionRelevance::Global,
                    _ => return None,
                };
                Some((rank, index, note))
            })
            .collect();
        ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
        ranked.into_iter().map(|(_, _, note)| note).collect()
    }

    /// Returns identifiers of notes whose bound host or group no longer exists (R2).
    #[must_use]
    pub fn dangling_ids(
        &self,
        host_exists: impl Fn(HostId) -> bool,
        group_exists: impl Fn(&GroupPath) -> bool,
    ) -> Vec<NoteId> {
        self.notes
            .iter()
            .filter(|note| note.is_dangling(&host_exists, &group_exists))
            .map(Note::id)
            .collect()
    }

    /// Validates a deserialized note library strictly (R2, R4).
    ///
    /// # Errors
    ///
    /// Returns the reason the document cannot be used: unsupported format version,
    /// duplicate note id, or any record that this build would refuse to create.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != NOTES_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not the version this build writes ({NOTES_FORMAT_VERSION}). The notes library was not loaded and nothing was overwritten.",
                self.version
            ));
        }
        let mut seen = HashSet::new();
        for note in &self.notes {
            check_title(&note.title).map_err(|problem| {
                format!("the note {} has an unusable title: {problem}", note.id)
            })?;
            check_body(&note.body).map_err(|problem| {
                format!("the note {} has an unusable body: {problem}", note.id)
            })?;
            if note.tags.len() > MAX_NOTE_TAGS {
                return Err(format!(
                    "the note {} has {} tags, more than the {MAX_NOTE_TAGS} limit",
                    note.id,
                    note.tags.len()
                ));
            }
            for tag in &note.tags {
                check_tag(tag).map_err(|problem| {
                    format!("the note {} has an unusable tag: {problem}", note.id)
                })?;
            }
            if !seen.insert(note.id) {
                return Err(format!(
                    "two runbook notes share the id {}; the library was not loaded",
                    note.id
                ));
            }
        }
        if self.templates.len() > MAX_NOTE_TEMPLATES {
            return Err(format!(
                "the notes library has {} templates, more than the {MAX_NOTE_TEMPLATES} limit",
                self.templates.len()
            ));
        }
        let mut seen_templates = HashSet::new();
        for tpl in &self.templates {
            let trimmed_id = tpl.id.trim();
            if trimmed_id.is_empty() || trimmed_id.chars().any(char::is_control) {
                return Err("a note template has an invalid id".to_owned());
            }
            if !seen_templates.insert(trimmed_id) {
                return Err(format!(
                    "two note templates share the id \"{}\"; the library was not loaded",
                    tpl.id
                ));
            }
            check_template_name(&tpl.name).map_err(|problem| {
                format!(
                    "the note template {} has an unusable name: {problem}",
                    tpl.id
                )
            })?;
            check_optional_title_template(&tpl.title_template).map_err(|problem| {
                format!(
                    "the note template {} has an unusable title template: {problem}",
                    tpl.id
                )
            })?;
            check_body(&tpl.body).map_err(|problem| {
                format!(
                    "the note template {} has an unusable body: {problem}",
                    tpl.id
                )
            })?;
            if tpl.tags.len() > MAX_NOTE_TAGS {
                return Err(format!(
                    "the note template {} has {} tags, more than the {MAX_NOTE_TAGS} limit",
                    tpl.id,
                    tpl.tags.len()
                ));
            }
            for tag in &tpl.tags {
                check_tag(tag).map_err(|problem| {
                    format!(
                        "the note template {} has an unusable tag: {problem}",
                        tpl.id
                    )
                })?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_cover_global_host_and_group_scopes_and_validate_strictly() {
        let mut book = NoteBook::new();
        let host_id = HostId::new();
        let prod = GroupPath::parse("Prod").expect("path");
        let prod_web = GroupPath::parse("Prod/Web").expect("path");

        let g_id = book
            .create(
                "  Incident Checklist  ",
                ["ops".to_owned(), "OPS".to_owned(), "  linux ".to_owned()],
                NoteScope::Global,
                "# Steps\n```bash\nuptime\n```",
                100,
            )
            .expect("global note");
        let h_id = book
            .create(
                "Web-01 Restart",
                ["nginx".to_owned()],
                NoteScope::Host { host_id },
                "```sh\nsystemctl restart nginx\n```",
                101,
            )
            .expect("host note");
        let grp_id = book
            .create(
                "Prod Deployment",
                ["deploy".to_owned()],
                NoteScope::Group {
                    group_path: prod.clone(),
                },
                "Check canary metrics",
                102,
            )
            .expect("group note");

        let global = book.get(g_id).expect("global exists");
        assert_eq!(global.title(), "Incident Checklist");
        assert_eq!(
            global.tags(),
            &["ops", "linux"],
            "deduplicated case-insensitively"
        );
        assert!(global.scope().is_global());

        // Session view prioritizes host -> group (including ancestor) -> global.
        let ordered = book.for_session(Some(host_id), Some(&prod_web));
        let ids: Vec<NoteId> = ordered.into_iter().map(Note::id).collect();
        assert_eq!(ids, vec![h_id, grp_id, g_id]);

        // Unrelated session only sees global notes.
        let other = book.for_session(Some(HostId::new()), None);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].id(), g_id);

        // Search matches title, body, tags, and group path.
        assert_eq!(book.search("nginx", None, None).len(), 1);
        assert_eq!(book.search("canary", None, None).len(), 1);
        assert_eq!(book.search("prod", None, None).len(), 1);
        assert_eq!(book.search("", Some("LINUX"), None).len(), 1);
        assert_eq!(book.search("", None, Some(&NoteScope::Global)).len(), 1);
    }

    #[test]
    fn invalid_titles_tags_and_bodies_are_refused() {
        let mut book = NoteBook::new();
        assert_eq!(
            book.create("   ", [], NoteScope::Global, "body", 1),
            Err(NoteProblem::EmptyTitle)
        );
        assert_eq!(
            book.create("line1\nline2", [], NoteScope::Global, "body", 1),
            Err(NoteProblem::ControlCharacterInTitle)
        );
        assert_eq!(
            book.create(
                "t".repeat(MAX_NOTE_TITLE_CHARS + 1),
                [],
                NoteScope::Global,
                "",
                1
            ),
            Err(NoteProblem::TitleTooLong {
                max: MAX_NOTE_TITLE_CHARS
            })
        );
        assert_eq!(
            book.create(
                "ok",
                [],
                NoteScope::Global,
                "x".repeat(MAX_NOTE_BODY_CHARS + 1),
                1
            ),
            Err(NoteProblem::BodyTooLong {
                max: MAX_NOTE_BODY_CHARS
            })
        );
        assert_eq!(
            book.create("ok", ["  ".to_owned()], NoteScope::Global, "", 1),
            Err(NoteProblem::EmptyTag)
        );
        assert_eq!(
            book.create(
                "ok",
                ["a".repeat(MAX_NOTE_TAG_CHARS + 1)],
                NoteScope::Global,
                "",
                1
            ),
            Err(NoteProblem::TagTooLong {
                max: MAX_NOTE_TAG_CHARS
            })
        );
        let too_many: Vec<String> = (0..=MAX_NOTE_TAGS).map(|i| format!("t{i}")).collect();
        assert_eq!(
            book.create("ok", too_many, NoteScope::Global, "", 1),
            Err(NoteProblem::TooManyTags { max: MAX_NOTE_TAGS })
        );
        assert!(book.is_empty());
    }

    #[test]
    fn dangling_scopes_are_detected_and_notes_can_be_rebound_or_group_renamed() {
        let mut book = NoteBook::new();
        let kept_host = HostId::new();
        let deleted_host = HostId::new();
        let prod = GroupPath::parse("Prod").expect("path");
        let staging = GroupPath::parse("Staging").expect("path");
        let prod_api = GroupPath::parse("Prod/Api").expect("path");

        let host_note = book
            .create(
                "Deleted host note",
                [],
                NoteScope::Host {
                    host_id: deleted_host,
                },
                "keep me",
                1,
            )
            .expect("created");
        let group_note = book
            .create(
                "Group note",
                [],
                NoteScope::Group {
                    group_path: prod_api.clone(),
                },
                "keep me too",
                2,
            )
            .expect("created");
        let global_note = book
            .create("Global", [], NoteScope::Global, "ok", 3)
            .expect("created");

        let mut groups = GroupBook::new();
        groups.insert(&staging).expect("inserted");
        let dangling = book.dangling_ids(|id| id == kept_host, |p| groups.contains(p));
        assert_eq!(dangling, vec![host_note, group_note]);
        assert!(
            !book
                .get(global_note)
                .expect("exists")
                .is_dangling(|id| id == kept_host, |p| groups.contains(p))
        );

        // Rebinding preserves body and clears dangling status.
        book.rebind_scope(host_note, NoteScope::Host { host_id: kept_host }, 10)
            .expect("rebound");
        assert_eq!(book.get(host_note).expect("exists").body(), "keep me");
        assert_eq!(book.get(host_note).expect("exists").updated_unix(), 10);

        // Renaming Prod -> Staging updates Prod/Api -> Staging/Api.
        assert_eq!(book.rename_group(&prod, &staging, 11), 1);
        assert_eq!(
            book.get(group_note).expect("exists").scope(),
            &NoteScope::Group {
                group_path: GroupPath::parse("Staging/Api").expect("path")
            }
        );
        groups
            .insert(&GroupPath::parse("Staging/Api").expect("path"))
            .expect("inserted");
        assert!(
            book.dangling_ids(|id| id == kept_host, |p| groups.contains(p))
                .is_empty()
        );
    }

    #[test]
    fn extract_code_blocks_handles_backticks_tildes_nested_and_multiline() {
        let md = "\
# Runbook

Check disk:
```bash
df -h
```

Empty block ignored:
```
   
```

Multi-line tilde block with CRLF:
~~~sh\r
systemctl status nginx\r
journalctl -u nginx -n 20\r
~~~

Nested fence:
````markdown
```bash
echo nested
```
````

Unclosed fence at EOF:
```sql
SELECT 1;
";
        let blocks = extract_code_blocks(md);
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0].language.as_deref(), Some("bash"));
        assert_eq!(blocks[0].code, "df -h");
        assert!(!blocks[0].is_multiline());
        assert_eq!(blocks[0].index, 0);

        assert_eq!(blocks[1].language.as_deref(), Some("sh"));
        assert_eq!(
            blocks[1].code,
            "systemctl status nginx\njournalctl -u nginx -n 20"
        );
        assert!(blocks[1].is_multiline());
        assert_eq!(blocks[1].line_count(), 2);

        assert_eq!(blocks[2].language.as_deref(), Some("markdown"));
        assert_eq!(blocks[2].code, "```bash\necho nested\n```");

        assert_eq!(blocks[3].language.as_deref(), Some("sql"));
        assert_eq!(blocks[3].code, "SELECT 1;\n");
    }

    #[test]
    fn append_body_and_json_round_trip_preserve_records_without_secret_keys() {
        let mut book = NoteBook::new();
        let id = book
            .create("Fix", ["ops".to_owned()], NoteScope::Global, "Step 1", 10)
            .expect("created");
        book.append_body(id, "Step 2", 20).expect("appended");
        assert_eq!(book.get(id).expect("exists").body(), "Step 1\n\nStep 2");
        assert_eq!(book.get(id).expect("exists").updated_unix(), 20);

        let json = serde_json::to_string_pretty(&book).expect("encodes");
        for forbidden in ["password", "passphrase", "secret", "token", "private_key"] {
            assert!(!json.to_ascii_lowercase().contains(forbidden), "{json}");
        }
        let decoded: NoteBook = serde_json::from_str(&json).expect("decodes");
        assert_eq!(decoded, book);
        assert_eq!(decoded.validate(), Ok(()));
    }

    #[test]
    fn validation_rejects_duplicate_ids_and_unknown_versions() {
        let future: NoteBook =
            serde_json::from_str(r#"{"version":9,"notes":[]}"#).expect("decodes");
        assert!(future.validate().is_err());

        let dup = concat!(
            r#"{"version":1,"notes":["#,
            r#"{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","title":"a","body":"1"},"#,
            r#"{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","title":"b","body":"2"}]}"#
        );
        let book: NoteBook = serde_json::from_str(dup).expect("decodes");
        assert!(book.validate().is_err());
    }

    #[test]
    fn pinned_is_backward_compatible_with_v0_4_56_json_and_omitted_when_false() {
        // Legacy v0.4.56 note without `pinned` loads as unpinned.
        let legacy = concat!(
            r#"{"version":1,"notes":[{"#,
            r#""id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","#,
            r#""title":"Legacy Note","#,
            r#""tags":["ops"],"#,
            r#""scope":{"kind":"global"},"#,
            r#""body":"echo ok","#,
            r#""updated_unix":100}]}"#
        );
        let mut book: NoteBook = serde_json::from_str(legacy).expect("decodes legacy");
        assert_eq!(book.validate(), Ok(()));
        let id = book.notes()[0].id();
        assert!(!book.get(id).expect("exists").pinned());

        // Re-serializing an unpinned note omits `pinned` for downgrade compatibility.
        let unpinned_json = serde_json::to_string(&book).expect("encodes");
        assert!(!unpinned_json.contains("pinned"), "{unpinned_json}");

        // Pinning sets `pinned: true` and survives update & JSON round-trip.
        assert!(book.toggle_pinned(id, 110).expect("toggled"));
        assert!(book.get(id).expect("exists").pinned());
        book.update(
            id,
            "Legacy Note Updated",
            ["ops".to_owned()],
            NoteScope::Global,
            "echo ok",
            120,
        )
        .expect("updated");
        assert!(book.get(id).expect("exists").pinned());

        let pinned_json = serde_json::to_string(&book).expect("encodes");
        assert!(pinned_json.contains(r#""pinned":true"#), "{pinned_json}");
        let round_trip: NoteBook = serde_json::from_str(&pinned_json).expect("decodes");
        assert_eq!(round_trip, book);

        // Unpinning omits `pinned` again.
        book.set_pinned(id, false, 130).expect("unpinned");
        assert!(!book.get(id).expect("exists").pinned());
        let unpinned_again = serde_json::to_string(&book).expect("encodes");
        assert!(!unpinned_again.contains("pinned"), "{unpinned_again}");
    }

    #[test]
    fn toggle_markdown_task_line_handles_markers_crlf_fences_and_bounds() {
        let body = "# Checklist\r\n- [ ] Check nginx\r\n  * [X] Verify TLS\r\n1. [ ] Reload\r\n```md\r\n- [ ] inside fence\r\n```\r\n- plain item";
        let toggled0 = toggle_markdown_task_line(body, 1).expect("line 1 toggled");
        assert!(toggled0.contains("- [x] Check nginx\r\n"), "{toggled0}");
        // Re-toggling restores original byte-for-byte.
        assert_eq!(
            toggle_markdown_task_line(&toggled0, 1).as_deref(),
            Some(body)
        );

        // Uppercase [X] flips to [ ].
        let toggled2 = toggle_markdown_task_line(body, 2).expect("line 2 toggled");
        assert!(toggled2.contains("  * [ ] Verify TLS\r\n"), "{toggled2}");

        // Ordered list task flips cleanly.
        let toggled3 = toggle_markdown_task_line(body, 3).expect("line 3 toggled");
        assert!(toggled3.contains("1. [x] Reload\r\n"), "{toggled3}");

        // Fenced code block, heading, plain list item, and out-of-range return None.
        assert_eq!(toggle_markdown_task_line(body, 0), None);
        assert_eq!(toggle_markdown_task_line(body, 5), None);
        assert_eq!(toggle_markdown_task_line(body, 7), None);
        assert_eq!(toggle_markdown_task_line(body, 99), None);

        // Bare checkbox with no trailing text works too.
        assert_eq!(
            toggle_markdown_task_line("- [ ]", 0).as_deref(),
            Some("- [x]")
        );
        // Missing space after `]` is not a GFM task item.
        assert_eq!(toggle_markdown_task_line("- [ ]tight", 0), None);

        // NoteBook::toggle_task_line persists body and updates timestamp.
        let mut book = NoteBook::new();
        let id = book
            .create("Tasks", [], NoteScope::Global, "- [ ] Step 1", 10)
            .expect("created");
        assert!(book.toggle_task_line(id, 0, 20).expect("toggled"));
        assert_eq!(book.get(id).expect("exists").body(), "- [x] Step 1");
        assert_eq!(book.get(id).expect("exists").updated_unix(), 20);
        assert!(!book.toggle_task_line(id, 5, 30).expect("noop"));
        assert_eq!(book.get(id).expect("exists").updated_unix(), 20);
    }

    #[test]
    fn template_var_extraction_and_single_pass_substitution() {
        let cmd = "ssh {{user}}@{{host-1}} 'systemctl restart {{service_name}} && echo {{user}}'";
        assert_eq!(
            extract_template_vars(cmd),
            vec!["user", "host-1", "service_name"]
        );

        // Invalid syntax is ignored while whitespace-tolerant `{{ var }}` is accepted.
        assert!(extract_template_vars("echo {{}} {{ bad name }} {{a.b}} {single}").is_empty());
        assert_eq!(
            extract_template_vars("echo {{  service  }} {{ host : prod-01 }}"),
            vec!["service", "host"]
        );
        assert_eq!(
            extract_template_var_specs("echo {{  service  }} {{ host : prod-01 }}"),
            vec![
                TemplateVarSpec {
                    name: "service".to_owned(),
                    default: None,
                },
                TemplateVarSpec {
                    name: "host".to_owned(),
                    default: Some("prod-01".to_owned()),
                },
            ]
        );
        let mut ws_vals = HashMap::new();
        ws_vals.insert("service".to_owned(), "nginx".to_owned());
        ws_vals.insert("host".to_owned(), "web-01".to_owned());
        assert_eq!(
            substitute_template_vars(
                "docker inspect --format '\\{{.State.Status}}' {{ service }} on {{ host : prod-01 }} and \\{{service}}",
                &ws_vals,
            ),
            "docker inspect --format '{{.State.Status}}' nginx on web-01 and {{service}}"
        );
        assert_eq!(
            extract_template_vars(
                "docker inspect --format '\\{{.State.Status}}' \\{{ignored}} {{container}}"
            ),
            vec!["container"]
        );

        // Single-pass substitution never re-expands substituted values and leaves missing vars intact.
        let mut values = HashMap::new();
        values.insert("user".to_owned(), "{{host-1}}".to_owned());
        values.insert("host-1".to_owned(), "prod.example.com".to_owned());
        let resolved = substitute_template_vars(cmd, &values);
        assert_eq!(
            resolved,
            "ssh {{host-1}}@prod.example.com 'systemctl restart {{service_name}} && echo {{host-1}}'"
        );

        // Triple braces extract and substitute the inner `{{var}}`.
        assert_eq!(extract_template_vars("{{{svc}}}"), vec!["svc"]);
        let mut svc_map = HashMap::new();
        svc_map.insert("svc".to_owned(), "nginx".to_owned());
        assert_eq!(substitute_template_vars("{{{svc}}}", &svc_map), "{nginx}");

        // Defaults `{{var:default}}` are extracted and substituted cleanly.
        let with_defaults = "kubectl logs {{pod}} -n {{namespace:default}} --tail={{lines:200}}";
        let specs = extract_template_var_specs(with_defaults);
        assert_eq!(
            specs,
            vec![
                TemplateVarSpec {
                    name: "pod".to_owned(),
                    default: None
                },
                TemplateVarSpec {
                    name: "namespace".to_owned(),
                    default: Some("default".to_owned())
                },
                TemplateVarSpec {
                    name: "lines".to_owned(),
                    default: Some("200".to_owned())
                },
            ]
        );
        let mut vals = HashMap::new();
        vals.insert("pod".to_owned(), "api-0".to_owned());
        vals.insert("namespace".to_owned(), "prod".to_owned());
        vals.insert("lines".to_owned(), "50".to_owned());
        assert_eq!(
            substitute_template_vars(with_defaults, &vals),
            "kubectl logs api-0 -n prod --tail=50"
        );
    }

    #[test]
    fn count_and_reset_markdown_tasks_skip_fenced_blocks() {
        let body = "# Deploy\r\n- [x] Build\r\n- [ ] Verify\r\n  * [X] Tag\r\n```md\r\n- [x] Inside code\r\n```";
        assert_eq!(count_markdown_tasks(body), (2, 3));
        let reset = reset_markdown_tasks(body).expect("reset changes checked tasks");
        assert_eq!(count_markdown_tasks(&reset), (0, 3));
        assert!(reset.contains("- [ ] Build\r\n"));
        assert!(reset.contains("  * [ ] Tag\r\n"));
        assert!(reset.contains("- [x] Inside code\r\n"));
        assert_eq!(reset_markdown_tasks(&reset), None);

        let mut book = NoteBook::new();
        let id = book
            .create("Deploy", [], NoteScope::Global, body, 10)
            .expect("created");
        assert!(book.reset_tasks(id, 25).expect("reset"));
        assert_eq!(
            count_markdown_tasks(book.get(id).expect("exists").body()),
            (0, 3)
        );
        assert_eq!(book.get(id).expect("exists").updated_unix(), 25);
        assert!(!book.reset_tasks(id, 30).expect("already clean"));
        assert_eq!(book.get(id).expect("exists").updated_unix(), 25);
    }

    #[test]
    fn risky_shell_command_detection_and_imported_markdown_parsing() {
        assert!(is_risky_shell_command("sudo rm -rf /var/data"));
        assert!(is_risky_shell_command("kubectl delete pod api-0"));
        assert!(is_risky_shell_command("DROP TABLE users;"));
        assert!(!is_risky_shell_command(
            "# rm -rf /tmp/old\nls -la /var/log"
        ));
        assert!(!is_risky_shell_command("systemctl status nginx"));

        let raw = "---\ntitle: \"Restart Nginx\"\ntags: [ops, nginx]\n---\n\nCheck config:\n```sh\nnginx -t\n```";
        let (title, tags, body) = parse_imported_markdown("fallback", raw);
        assert_eq!(title, "Restart Nginx");
        assert_eq!(tags, vec!["ops", "nginx"]);
        assert!(body.starts_with("Check config:"));

        let h1_raw = "# Disk Cleanup\n\n- [ ] Check `df -h`";
        let (title2, tags2, body2) = parse_imported_markdown("disk", h1_raw);
        assert_eq!(title2, "Disk Cleanup");
        assert!(tags2.is_empty());
        assert_eq!(body2, "- [ ] Check `df -h`");
    }

    #[test]
    fn lossless_yaml_frontmatter_round_trips_title_tags_scope_pinned_and_body() {
        let host_id = HostId::new();
        let group_path = GroupPath::parse("Prod/Edge").expect("path");
        let cases = [
            (
                "Restart \"Nginx\": Phase 1",
                vec!["ops".to_owned(), "prod-web".to_owned()],
                NoteScope::Host { host_id },
                true,
                "# Steps\n\n```sh\nnginx -t\n```\n",
            ),
            (
                "Group Deploy",
                vec![],
                NoteScope::Group { group_path },
                false,
                "",
            ),
            (
                "Global Notes",
                vec!["incident".to_owned()],
                NoteScope::Global,
                true,
                "\nLeading blank line preserved",
            ),
        ];

        for (title, tags, scope, pinned, body) in cases {
            let formatted = format_note_markdown_parts(title, &tags, &scope, pinned, body);
            let parsed = parse_imported_markdown_full("fallback", &formatted);
            assert_eq!(parsed.title, title);
            assert_eq!(parsed.tags, tags);
            assert_eq!(parsed.scope, Some(scope));
            assert_eq!(parsed.pinned, Some(pinned));
            assert_eq!(parsed.body, body);
        }

        // External markdown with block-list tags and no scope/pinned parses gracefully.
        let external =
            "---\ntitle: 'External Runbook'\ntags:\n  - k8s\n  - \"on-call\"\n---\n\nRun checks.";
        let parsed = parse_imported_markdown_full("fallback", external);
        assert_eq!(parsed.title, "External Runbook");
        assert_eq!(parsed.tags, vec!["k8s", "on-call"]);
        assert_eq!(parsed.scope, None);
        assert_eq!(parsed.pinned, None);
        assert_eq!(parsed.body, "Run checks.");
    }

    #[test]
    fn custom_note_templates_round_trip_and_preserve_v0_6_2_compat() {
        // Legacy v0.6.2 notes.json without templates loads cleanly and omits templates on re-encode.
        let legacy = r#"{"version":1,"notes":[]}"#;
        let mut book: NoteBook = serde_json::from_str(legacy).expect("decodes legacy");
        assert_eq!(book.validate(), Ok(()));
        assert!(book.templates().is_empty());
        assert!(book.is_completely_empty());
        assert!(
            !serde_json::to_string(&book)
                .expect("encodes")
                .contains("templates")
        );

        let tpl_id = book
            .create_template(
                "Incident Postmortem",
                "Incident: {{service}}",
                ["ops".to_owned(), "OPS".to_owned(), "incident".to_owned()],
                "## Timeline\n- [ ] Root cause\n",
            )
            .expect("template created");
        assert!(book.is_empty(), "notes list still empty");
        assert!(!book.is_completely_empty(), "book holds a custom template");
        let tpl = book.get_template(&tpl_id).expect("exists");
        assert_eq!(tpl.tags, vec!["ops", "incident"]);

        book.update_template(
            &tpl_id,
            "Incident Review",
            "Review: {{service}}",
            ["postmortem".to_owned()],
            "## Summary\n",
        )
        .expect("updated");

        let json = serde_json::to_string_pretty(&book).expect("encodes");
        for forbidden in ["password", "passphrase", "secret", "token", "private_key"] {
            assert!(!json.to_ascii_lowercase().contains(forbidden), "{json}");
        }
        let decoded: NoteBook = serde_json::from_str(&json).expect("decodes");
        assert_eq!(decoded, book);
        assert_eq!(decoded.validate(), Ok(()));

        assert!(book.remove_template(&tpl_id).is_some());
        assert!(book.is_completely_empty());
    }
}
