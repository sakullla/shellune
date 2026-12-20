//! Saved commands: a name and the text of a command (R6).
//!
//! A snippet is a record, not an action. Loading a library starts nothing, types
//! nothing and sends nothing to a terminal; only the window can offer a body to the
//! active pane, and it always goes through that pane's own confirmation path. The
//! model deliberately has no field for a password, a passphrase, a private key or a
//! token: a shortcut command is ordinary local text, and the editor says so.
//!
//! The file is versioned so a library written by a newer build is reported instead of
//! being half-read, and every record is checked on the way in: a name or a body that
//! this build would refuse to create is also refused when it is read.
//!
//! A library whose records use tags or a folder (R2) is written as format 2, so a build
//! that does not know those fields refuses it by version instead of failing on an
//! unknown field. A library without them is still written as format 1, byte for byte as
//! before, so devices that do not use the new fields need not upgrade together.
//!
//! A body may hold variables (`{{name}}`, `{{name:default}}`); [`parse_template`] reads
//! them. They are not stored separately: the body is the single source of truth.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

use crate::group::GroupPath;

/// The format a library without tags, folders, or segmented send options is written as.
pub const SNIPPETS_FORMAT_VERSION: u32 = 1;

/// The format a library whose records carry tags or folders (without format 3
/// segmented send options) is written as.
pub const SNIPPETS_V2_FORMAT_VERSION: u32 = 2;

/// The newest format this build reads and writes: a library whose records carry
/// segmented send options (`send_mode` / `line_delay_ms`, R6).
pub const SNIPPETS_MAX_FORMAT_VERSION: u32 = 3;

/// Maximum allowed inter-line delay when sending a snippet line by line, in
/// milliseconds (10 seconds, R6).
pub const MAX_SNIPPET_LINE_DELAY_MS: u32 = 10_000;

/// How a multi-line snippet is sent to a terminal session (R6).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SnippetSendMode {
    /// Send the entire snippet body at once (default).
    #[default]
    AllAtOnce,
    /// Send the snippet body one line at a time, waiting [`Snippet::line_delay_ms`]
    /// between consecutive lines.
    LineByLine,
}

impl SnippetSendMode {
    /// Every send mode, in chooser order.
    pub const ALL: [Self; 2] = [Self::AllAtOnce, Self::LineByLine];
}

/// The most tags one snippet can carry.
pub const MAX_SNIPPET_TAGS: usize = 16;

/// The longest tag, in characters.
pub const MAX_SNIPPET_TAG_CHARS: usize = 32;

/// The longest name a snippet can have, in characters.
///
/// The list, the palette and the editor all draw the name on one line, so the limit
/// keeps a name readable there; a longer name is refused with its reason rather than
/// quietly shortened, because a shortened name is not the name the user typed.
pub const MAX_SNIPPET_NAME_CHARS: usize = 64;

/// The longest body a snippet can hold, in characters.
///
/// Multi-line bodies are expected — a snippet is the place a repeated command line or
/// short block goes — so the limit is generous; it exists so one record cannot make the
/// library file unbounded.
pub const MAX_SNIPPET_BODY_CHARS: usize = 8_000;

/// Why a snippet cannot be created, changed or read.
///
/// Each variant is a sentence the editor can show, because "invalid command" does not
/// tell a user what to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnippetProblem {
    /// The name is empty or only spaces.
    EmptyName,
    /// The name is longer than [`MAX_SNIPPET_NAME_CHARS`] characters.
    NameTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The body is empty or only spaces.
    EmptyBody,
    /// The body is longer than [`MAX_SNIPPET_BODY_CHARS`] characters.
    BodyTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The record being changed is not in the library.
    Unknown {
        /// The identifier that was asked for.
        id: SnippetId,
    },
    /// A tag is longer than [`MAX_SNIPPET_TAG_CHARS`] characters.
    TagTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A tag contains a control character.
    InvalidTag,
    /// More than [`MAX_SNIPPET_TAGS`] tags.
    TooManyTags {
        /// The limit that applies.
        max: usize,
    },
    /// The inter-line delay exceeds [`MAX_SNIPPET_LINE_DELAY_MS`] milliseconds (R6).
    LineDelayTooLong {
        /// Maximum allowed delay in milliseconds.
        max: u32,
    },
}

impl fmt::Display for SnippetProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(formatter, "a shortcut command needs a name"),
            Self::NameTooLong { max } => write!(
                formatter,
                "the name is longer than {max} characters; shorten it and save again"
            ),
            Self::EmptyBody => write!(
                formatter,
                "a shortcut command needs a command body; nothing would be inserted or run"
            ),
            Self::BodyTooLong { max } => write!(
                formatter,
                "the command body is longer than {max} characters; shorten it and save again"
            ),
            Self::Unknown { id } => write!(
                formatter,
                "the shortcut command {id} is not in this library any more; reload the list"
            ),
            Self::TagTooLong { max } => write!(
                formatter,
                "a tag is longer than {max} characters; shorten it and save again"
            ),
            Self::InvalidTag => write!(formatter, "a tag cannot contain control characters"),
            Self::TooManyTags { max } => {
                write!(formatter, "a shortcut command can carry at most {max} tags")
            }
            Self::LineDelayTooLong { max } => {
                write!(
                    formatter,
                    "the line delay cannot exceed {max} milliseconds; lower it and save again"
                )
            }
        }
    }
}

/// Identifies one saved command.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnippetId(Uuid);

impl SnippetId {
    /// Creates a fresh random identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Wraps an identifier that was persisted earlier.
    #[must_use]
    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// Returns the underlying value, for storage keys and logging.
    #[must_use]
    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for SnippetId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SnippetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl fmt::Debug for SnippetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SnippetId({})", self.0)
    }
}

/// One saved command: a stable id, a name and the text to insert or run.
///
/// Tags and a folder (R2) organise the list; they are absent on a record that has none,
/// so such a record keeps the shape an older build wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snippet {
    id: SnippetId,
    name: String,
    body: String,
    /// Free labels the list filters by, trimmed and without repeats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    /// The folder the list files the record under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<GroupPath>,
    /// Optional send mode override (`None` means [`SnippetSendMode::AllAtOnce`], R6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    send_mode: Option<SnippetSendMode>,
    /// Optional delay in milliseconds between lines when sending line-by-line (0..=10,000, R6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line_delay_ms: Option<u32>,
}

impl Snippet {
    /// A record with a fresh id.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetProblem`] when the name or the body is empty, only spaces, or
    /// past its limit.
    pub fn new(name: impl Into<String>, body: impl Into<String>) -> Result<Self, SnippetProblem> {
        let name = name.into();
        let body = body.into();
        check_name(&name)?;
        check_body(&body)?;
        Ok(Self {
            id: SnippetId::new(),
            name: name.trim().to_owned(),
            body,
            tags: Vec::new(),
            folder: None,
            send_mode: None,
            line_delay_ms: None,
        })
    }

    /// The tags the list filters by.
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// The folder the record is filed under, when it has one.
    #[must_use]
    pub fn folder(&self) -> Option<&GroupPath> {
        self.folder.as_ref()
    }

    /// How this snippet is sent to a terminal (defaults to [`SnippetSendMode::AllAtOnce`], R6).
    #[must_use]
    pub fn send_mode(&self) -> SnippetSendMode {
        self.send_mode.unwrap_or_default()
    }

    /// Inter-line delay in milliseconds when sending line-by-line (defaults to `0`, R6).
    #[must_use]
    pub fn line_delay_ms(&self) -> u32 {
        self.line_delay_ms.unwrap_or(0)
    }

    /// The explicitly stored inter-line delay, if configured.
    #[must_use]
    pub fn line_delay_ms_option(&self) -> Option<u32> {
        self.line_delay_ms
    }

    /// Whether the record uses a field only a format 2 library holds.
    #[must_use]
    pub fn needs_format_v2(&self) -> bool {
        !self.tags.is_empty() || self.folder.is_some()
    }

    /// Whether the record uses a field only a format 3 library holds (R6).
    #[must_use]
    pub fn needs_format_v3(&self) -> bool {
        self.send_mode.is_some() || self.line_delay_ms.is_some()
    }

    /// The variables the body asks for, in the order they first appear.
    #[must_use]
    pub fn variables(&self) -> Vec<TemplateVariable> {
        Template::parse_lenient(&self.body).variables()
    }

    /// The identifier this record keeps for its whole life, in the file and in the
    /// palette, so a rename never becomes a different entry.
    #[must_use]
    pub fn id(&self) -> SnippetId {
        self.id
    }

    /// The name shown in the list, the palette and the editor.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The text offered to the terminal: what "insert" writes and what "run" runs.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }

    /// How many lines the body has, counted the way a terminal would run it.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.body.lines().count().max(1)
    }

    /// Whether the body would need the terminal's paste confirmation.
    ///
    /// The decision itself belongs to the terminal, which owns the rule; this only says
    /// whether the body is more than one line, which is what the list and the editor
    /// mark so a user knows a confirmation will appear before anything is sent.
    #[must_use]
    pub fn is_multiline(&self) -> bool {
        self.body.contains(['\n', '\r'])
    }
}

/// Checks a name a user typed or a file holds.
///
/// # Errors
///
/// Returns [`SnippetProblem::EmptyName`] or [`SnippetProblem::NameTooLong`].
pub fn check_name(name: &str) -> Result<(), SnippetProblem> {
    if name.trim().is_empty() {
        return Err(SnippetProblem::EmptyName);
    }
    if name.trim().chars().count() > MAX_SNIPPET_NAME_CHARS {
        return Err(SnippetProblem::NameTooLong {
            max: MAX_SNIPPET_NAME_CHARS,
        });
    }
    Ok(())
}

/// Trims, de-duplicates (case-insensitively) and checks a list of tags.
///
/// Blank entries are dropped, so an editor that submits an empty chip saves nothing
/// for it.
///
/// # Errors
///
/// Returns [`SnippetProblem::TagTooLong`], [`SnippetProblem::InvalidTag`] or
/// [`SnippetProblem::TooManyTags`].
pub fn normalize_tags(
    tags: impl IntoIterator<Item = impl Into<String>>,
) -> Result<Vec<String>, SnippetProblem> {
    let mut kept: Vec<String> = Vec::new();
    for tag in tags {
        let tag: String = tag.into();
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().any(char::is_control) {
            return Err(SnippetProblem::InvalidTag);
        }
        if tag.chars().count() > MAX_SNIPPET_TAG_CHARS {
            return Err(SnippetProblem::TagTooLong {
                max: MAX_SNIPPET_TAG_CHARS,
            });
        }
        if !kept
            .iter()
            .any(|seen| seen.to_lowercase() == tag.to_lowercase())
        {
            kept.push(tag.to_owned());
        }
    }
    if kept.len() > MAX_SNIPPET_TAGS {
        return Err(SnippetProblem::TooManyTags {
            max: MAX_SNIPPET_TAGS,
        });
    }
    Ok(kept)
}

/// Checks a body a user typed or a file holds.
///
/// # Errors
///
/// Returns [`SnippetProblem::EmptyBody`] or [`SnippetProblem::BodyTooLong`].
pub fn check_body(body: &str) -> Result<(), SnippetProblem> {
    if body.trim().is_empty() {
        return Err(SnippetProblem::EmptyBody);
    }
    if body.chars().count() > MAX_SNIPPET_BODY_CHARS {
        return Err(SnippetProblem::BodyTooLong {
            max: MAX_SNIPPET_BODY_CHARS,
        });
    }
    Ok(())
}

/// Checks a line delay value for line-by-line snippet sending (R6).
///
/// # Errors
///
/// Returns [`SnippetProblem::LineDelayTooLong`] when `delay_ms` exceeds
/// [`MAX_SNIPPET_LINE_DELAY_MS`].
pub fn check_line_delay_ms(delay_ms: u32) -> Result<(), SnippetProblem> {
    if delay_ms > MAX_SNIPPET_LINE_DELAY_MS {
        return Err(SnippetProblem::LineDelayTooLong {
            max: MAX_SNIPPET_LINE_DELAY_MS,
        });
    }
    Ok(())
}

/// A versioned library of saved commands.
///
/// The book is the file's content and nothing else: it holds no selection, no draft and
/// no pointer, so what is written is exactly what was saved. The version written is
/// decided by the content ([`Self::effective_version`]), not by the version read, which
/// is also why two libraries with the same records are equal whatever they were read
/// from.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnippetBook {
    version: u32,
    #[serde(default)]
    snippets: Vec<Snippet>,
}

impl PartialEq for SnippetBook {
    fn eq(&self, other: &Self) -> bool {
        self.snippets == other.snippets
    }
}

impl Eq for SnippetBook {}

impl Serialize for SnippetBook {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        /// The document in the order this build has always written it.
        #[derive(Serialize)]
        struct Document<'a> {
            version: u32,
            snippets: &'a [Snippet],
        }

        Document {
            version: self.effective_version(),
            snippets: &self.snippets,
        }
        .serialize(serializer)
    }
}

impl Default for SnippetBook {
    fn default() -> Self {
        Self::new()
    }
}

impl SnippetBook {
    /// An empty library at the current format version.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: SNIPPETS_FORMAT_VERSION,
            snippets: Vec::new(),
        }
    }

    /// The format version the library was read from (or the base version when new).
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The format version this library is written as: 3 when any record carries
    /// segmented send options (`send_mode` / `line_delay_ms`), 2 when any record
    /// carries tags or a folder, 1 otherwise (R6, R7).
    #[must_use]
    pub fn effective_version(&self) -> u32 {
        if self.snippets.iter().any(Snippet::needs_format_v3) {
            SNIPPETS_MAX_FORMAT_VERSION
        } else if self.snippets.iter().any(Snippet::needs_format_v2) {
            SNIPPETS_V2_FORMAT_VERSION
        } else {
            SNIPPETS_FORMAT_VERSION
        }
    }

    /// Every tag used in the library, sorted case-insensitively, without repeats.
    #[must_use]
    pub fn tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = Vec::new();
        for tag in self.snippets.iter().flat_map(|snippet| snippet.tags.iter()) {
            if !tags
                .iter()
                .any(|seen| seen.to_lowercase() == tag.to_lowercase())
            {
                tags.push(tag.clone());
            }
        }
        tags.sort_by_key(|tag| tag.to_lowercase());
        tags
    }

    /// Every folder used in the library, sorted.
    #[must_use]
    pub fn folders(&self) -> Vec<GroupPath> {
        let mut folders: Vec<GroupPath> = self
            .snippets
            .iter()
            .filter_map(|snippet| snippet.folder.clone())
            .collect();
        folders.sort();
        folders.dedup();
        folders
    }

    /// Every record, in the order the list shows them.
    #[must_use]
    pub fn snippets(&self) -> &[Snippet] {
        &self.snippets
    }

    /// How many records the library holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snippets.len()
    }

    /// Whether the library holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snippets.is_empty()
    }

    /// One record by id.
    #[must_use]
    pub fn get(&self, id: SnippetId) -> Option<&Snippet> {
        self.snippets.iter().find(|snippet| snippet.id == id)
    }

    /// Adds a record and returns its id.
    ///
    /// Two records may share a name: the id is what the palette and the list act on, so
    /// a duplicate name is a reading problem rather than a refusal.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetProblem`] when the name or the body is unusable.
    pub fn create(
        &mut self,
        name: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<SnippetId, SnippetProblem> {
        let snippet = Snippet::new(name, body)?;
        let id = snippet.id;
        self.snippets.push(snippet);
        Ok(id)
    }

    /// Replaces the name and the body of one record, keeping its id.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetProblem`] when the record is gone or the new name or body is
    /// unusable. Nothing is changed in that case.
    pub fn replace(
        &mut self,
        id: SnippetId,
        name: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<(), SnippetProblem> {
        let name = name.into();
        let body = body.into();
        check_name(&name)?;
        check_body(&body)?;
        let Some(snippet) = self.snippets.iter_mut().find(|snippet| snippet.id == id) else {
            return Err(SnippetProblem::Unknown { id });
        };
        snippet.name = name.trim().to_owned();
        snippet.body = body;
        Ok(())
    }

    /// Replaces the tags and the folder of one record, keeping everything else.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetProblem`] when the record is gone or a tag is unusable. Nothing
    /// is changed in that case.
    pub fn set_labels(
        &mut self,
        id: SnippetId,
        tags: impl IntoIterator<Item = impl Into<String>>,
        folder: Option<GroupPath>,
    ) -> Result<(), SnippetProblem> {
        let tags = normalize_tags(tags)?;
        let Some(snippet) = self.snippets.iter_mut().find(|snippet| snippet.id == id) else {
            return Err(SnippetProblem::Unknown { id });
        };
        snippet.tags = tags;
        snippet.folder = folder;
        Ok(())
    }

    /// Configures how one snippet is sent to a terminal (R6).
    ///
    /// Choosing [`SnippetSendMode::AllAtOnce`] clears both `send_mode` and
    /// `line_delay_ms` so records without segmented sending revert to format 1/2
    /// byte-for-byte.
    ///
    /// # Errors
    ///
    /// Returns [`SnippetProblem::LineDelayTooLong`] if `line_delay_ms` exceeds
    /// [`MAX_SNIPPET_LINE_DELAY_MS`], or [`SnippetProblem::Unknown`] if `id` is
    /// not in the library.
    pub fn set_send_options(
        &mut self,
        id: SnippetId,
        send_mode: SnippetSendMode,
        line_delay_ms: Option<u32>,
    ) -> Result<(), SnippetProblem> {
        if let Some(delay) = line_delay_ms {
            check_line_delay_ms(delay)?;
        }
        let Some(snippet) = self.snippets.iter_mut().find(|snippet| snippet.id == id) else {
            return Err(SnippetProblem::Unknown { id });
        };
        match send_mode {
            SnippetSendMode::AllAtOnce => {
                snippet.send_mode = None;
                snippet.line_delay_ms = None;
            }
            SnippetSendMode::LineByLine => {
                snippet.send_mode = Some(SnippetSendMode::LineByLine);
                snippet.line_delay_ms = line_delay_ms;
            }
        }
        Ok(())
    }

    /// Removes one record, returning what was removed.
    pub fn remove(&mut self, id: SnippetId) -> Option<Snippet> {
        let index = self.snippets.iter().position(|snippet| snippet.id == id)?;
        Some(self.snippets.remove(index))
    }

    /// Checks the document read from the file.
    ///
    /// A record this build would refuse to create is refused here too, so the library on
    /// screen is always a library the editor could have produced.
    ///
    /// # Errors
    ///
    /// Returns the reason the document cannot be used: a version this build does not
    /// write, a repeated id, or a record with an unusable name or body.
    pub fn validate(&self) -> Result<(), String> {
        if self.version == 0 || self.version > SNIPPETS_MAX_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not a version this build reads ({SNIPPETS_FORMAT_VERSION}-{SNIPPETS_MAX_FORMAT_VERSION}). The library was not loaded and nothing was overwritten.",
                self.version
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for snippet in &self.snippets {
            check_name(&snippet.name).map_err(|problem| {
                format!(
                    "the saved command {} has an unusable name: {problem}",
                    snippet.id
                )
            })?;
            check_body(&snippet.body).map_err(|problem| {
                format!(
                    "the saved command {} has an unusable body: {problem}",
                    snippet.id
                )
            })?;
            let normalized = normalize_tags(snippet.tags.iter().cloned()).map_err(|problem| {
                format!(
                    "the saved command {} has an unusable tag: {problem}",
                    snippet.id
                )
            })?;
            if normalized != snippet.tags {
                return Err(format!(
                    "the saved command {} has a blank or repeated tag",
                    snippet.id
                ));
            }
            if let Some(delay) = snippet.line_delay_ms {
                check_line_delay_ms(delay).map_err(|problem| {
                    format!(
                        "the saved command {} has an unusable line delay: {problem}",
                        snippet.id
                    )
                })?;
            }
            if !seen.insert(snippet.id) {
                return Err(format!(
                    "two saved commands share the id {}; the library was not loaded",
                    snippet.id
                ));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Variables in a body (R2)
// ---------------------------------------------------------------------------

/// What is wrong with one `{{...}}` in a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateErrorKind {
    /// `{{` without a closing `}}`.
    Unclosed,
    /// `{{}}` or `{{:default}}`: a variable without a name.
    EmptyName,
    /// A name with a character outside `[A-Za-z0-9_-]`, or one that starts with a
    /// digit or a dash.
    InvalidName,
    /// A variable that has neither a value nor a default when the body is filled in.
    MissingValue {
        /// The variable that is missing.
        name: String,
    },
}

/// A problem in a body's variables, with the byte range it is at.
///
/// The range is into the body as written, so an editor can underline exactly that
/// part; a body with problems is still sent with those parts kept as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateError {
    /// What is wrong.
    pub kind: TemplateErrorKind,
    /// Byte range of the offending `{{...}}` in the body.
    pub range: Range<usize>,
}

impl TemplateError {
    /// The 1-based line and character column the problem starts at in `body`.
    #[must_use]
    pub fn line_column(&self, body: &str) -> (usize, usize) {
        let before = &body[..self.range.start.min(body.len())];
        let line = before.matches('\n').count() + 1;
        let column = before
            .rsplit('\n')
            .next()
            .map_or(0, |last| last.chars().count())
            + 1;
        (line, column)
    }
}

impl fmt::Display for TemplateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TemplateErrorKind::Unclosed => write!(
                formatter,
                "the variable at byte {} has no closing }}}}",
                self.range.start
            ),
            TemplateErrorKind::EmptyName => write!(
                formatter,
                "the variable at byte {} has no name",
                self.range.start
            ),
            TemplateErrorKind::InvalidName => write!(
                formatter,
                "the variable at byte {} has a name that is not letters, digits, _ or -",
                self.range.start
            ),
            TemplateErrorKind::MissingValue { name } => {
                write!(formatter, "the variable {name} has no value")
            }
        }
    }
}

impl std::error::Error for TemplateError {}

/// One variable a body asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateVariable {
    /// The name, as written.
    pub name: String,
    /// The default, from the first occurrence that gives one.
    pub default: Option<String>,
}

/// One piece of a parsed body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplatePart {
    /// Text sent as it is (escapes already resolved, bad fragments kept as typed).
    Text(String),
    /// A variable to fill in.
    Variable {
        /// The name.
        name: String,
        /// The default given at this occurrence.
        default: Option<String>,
        /// Byte range of the `{{...}}` in the body.
        range: Range<usize>,
    },
}

/// A body read as text and variables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Template {
    parts: Vec<TemplatePart>,
    errors: Vec<TemplateError>,
}

/// Reads the variables of a body: `{{name}}`, `{{name:default}}`, and `\{{` for a
/// literal `{{` (R2).
///
/// A name is `[A-Za-z_][A-Za-z0-9_-]*`; spaces around it are allowed. The default is
/// everything after the first `:` up to the closing `}}`, as written.
///
/// # Errors
///
/// Returns the first [`TemplateError`] in the body, with its position. Use
/// [`Template::parse_lenient`] to keep going and send such parts as typed.
pub fn parse_template(body: &str) -> Result<Template, TemplateError> {
    let template = Template::parse_lenient(body);
    match template.errors.first() {
        Some(error) => Err(error.clone()),
        None => Ok(template),
    }
}

fn is_template_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl Template {
    /// Reads a body, keeping every bad `{{...}}` as literal text and recording why.
    #[must_use]
    pub fn parse_lenient(body: &str) -> Self {
        let mut parts: Vec<TemplatePart> = Vec::new();
        let mut errors: Vec<TemplateError> = Vec::new();
        let mut text = String::new();
        let mut index = 0;
        while index < body.len() {
            let rest = &body[index..];
            if rest.starts_with("\\{{") {
                text.push_str("{{");
                index += 3;
                continue;
            }
            if let Some(after) = rest.strip_prefix("{{") {
                let Some(close) = after.find("}}") else {
                    errors.push(TemplateError {
                        kind: TemplateErrorKind::Unclosed,
                        range: index..body.len(),
                    });
                    text.push_str(rest);
                    break;
                };
                let end = index + 2 + close + 2;
                let inner = &after[..close];
                let (name, default) = match inner.split_once(':') {
                    Some((name, default)) => (name.trim(), Some(default.to_owned())),
                    None => (inner.trim(), None),
                };
                let problem = if name.is_empty() {
                    Some(TemplateErrorKind::EmptyName)
                } else if !is_template_name(name) {
                    Some(TemplateErrorKind::InvalidName)
                } else {
                    None
                };
                match problem {
                    Some(kind) => {
                        errors.push(TemplateError {
                            kind,
                            range: index..end,
                        });
                        text.push_str(&body[index..end]);
                    }
                    None => {
                        if !text.is_empty() {
                            parts.push(TemplatePart::Text(std::mem::take(&mut text)));
                        }
                        parts.push(TemplatePart::Variable {
                            name: name.to_owned(),
                            default,
                            range: index..end,
                        });
                    }
                }
                index = end;
                continue;
            }
            let ch = rest.chars().next().unwrap_or_default();
            text.push(ch);
            index += ch.len_utf8().max(1);
        }
        if !text.is_empty() {
            parts.push(TemplatePart::Text(text));
        }
        Self { parts, errors }
    }

    /// The pieces of the body, in order.
    #[must_use]
    pub fn parts(&self) -> &[TemplatePart] {
        &self.parts
    }

    /// Every problem found, in body order.
    #[must_use]
    pub fn errors(&self) -> &[TemplateError] {
        &self.errors
    }

    /// Whether the body has any variable to fill in.
    #[must_use]
    pub fn has_variables(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, TemplatePart::Variable { .. }))
    }

    /// The variables, once each, in the order they first appear. A name used twice is
    /// filled in once; its default is the first one given.
    #[must_use]
    pub fn variables(&self) -> Vec<TemplateVariable> {
        let mut variables: Vec<TemplateVariable> = Vec::new();
        for part in &self.parts {
            let TemplatePart::Variable { name, default, .. } = part else {
                continue;
            };
            match variables.iter_mut().find(|seen| &seen.name == name) {
                Some(seen) => {
                    if seen.default.is_none() {
                        seen.default.clone_from(default);
                    }
                }
                None => variables.push(TemplateVariable {
                    name: name.clone(),
                    default: default.clone(),
                }),
            }
        }
        variables
    }

    /// The body with every variable replaced by its value, or else its default.
    ///
    /// Values are inserted literally and not read again, so a value that contains
    /// `{{x}}` stays as typed.
    ///
    /// # Errors
    ///
    /// Returns [`TemplateErrorKind::MissingValue`] for the first variable that has
    /// neither a value nor a default.
    pub fn render(&self, values: &HashMap<String, String>) -> Result<String, TemplateError> {
        let defaults = self.variables();
        let mut out = String::new();
        for part in &self.parts {
            match part {
                TemplatePart::Text(text) => out.push_str(text),
                TemplatePart::Variable { name, range, .. } => {
                    let value = values.get(name).map(String::as_str).or_else(|| {
                        defaults
                            .iter()
                            .find(|variable| &variable.name == name)
                            .and_then(|variable| variable.default.as_deref())
                    });
                    match value {
                        Some(value) => out.push_str(value),
                        None => {
                            return Err(TemplateError {
                                kind: TemplateErrorKind::MissingValue { name: name.clone() },
                                range: range.clone(),
                            });
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_created_record_keeps_its_name_and_body() {
        let mut book = SnippetBook::new();
        let id = book
            .create(
                "  deploy  ",
                "cargo build --release\n./target/release/shellune",
            )
            .expect("the record is created");
        let snippet = book.get(id).expect("the record is in the library");
        assert_eq!(snippet.name(), "deploy", "the name is trimmed");
        assert_eq!(
            snippet.body(),
            "cargo build --release\n./target/release/shellune",
            "the body is kept exactly as it was entered"
        );
        assert_eq!(snippet.line_count(), 2);
        assert!(snippet.is_multiline());
        assert_eq!(book.len(), 1);
        assert!(!book.is_empty());
    }

    #[test]
    fn an_empty_name_or_body_is_refused_with_its_own_reason() {
        let mut book = SnippetBook::new();
        assert_eq!(book.create("   ", "ls"), Err(SnippetProblem::EmptyName));
        assert_eq!(book.create("ls", "  \n "), Err(SnippetProblem::EmptyBody));
        assert!(book.is_empty(), "a refused record is not stored");
        assert_eq!(
            SnippetProblem::EmptyName.to_string(),
            "a shortcut command needs a name"
        );
        assert!(
            SnippetProblem::EmptyBody
                .to_string()
                .contains("command body"),
            "the body's reason says what is missing"
        );
    }

    #[test]
    fn a_name_or_body_past_its_limit_is_refused_rather_than_shortened() {
        let mut book = SnippetBook::new();
        let long_name = "n".repeat(MAX_SNIPPET_NAME_CHARS + 1);
        assert_eq!(
            book.create(long_name, "ls"),
            Err(SnippetProblem::NameTooLong {
                max: MAX_SNIPPET_NAME_CHARS
            })
        );
        let long_body = "x".repeat(MAX_SNIPPET_BODY_CHARS + 1);
        assert_eq!(
            book.create("big", long_body),
            Err(SnippetProblem::BodyTooLong {
                max: MAX_SNIPPET_BODY_CHARS
            })
        );
        assert!(book.is_empty());
        // Chinese characters count as characters, not bytes.
        let chinese = "命".repeat(MAX_SNIPPET_NAME_CHARS);
        assert!(book.create(chinese, "echo 你好").is_ok());
    }

    #[test]
    fn editing_keeps_the_id_and_deleting_returns_the_record() {
        let mut book = SnippetBook::new();
        let first = book.create("one", "echo 1").expect("created");
        let second = book.create("two", "echo 2").expect("created");

        book.replace(first, "one renamed", "echo 1\n")
            .expect("the record is changed");
        assert_eq!(book.get(first).map(Snippet::name), Some("one renamed"));
        assert_eq!(book.get(second).map(Snippet::name), Some("two"));
        assert_eq!(book.snippets()[0].id(), first, "the order is kept");

        let missing = SnippetId::new();
        assert_eq!(
            book.replace(missing, "gone", "echo"),
            Err(SnippetProblem::Unknown { id: missing })
        );
        assert_eq!(book.len(), 2, "a refused edit changes nothing");

        let removed = book.remove(first).expect("the record is removed");
        assert_eq!(removed.name(), "one renamed");
        assert!(book.get(first).is_none());
        assert!(book.remove(first).is_none(), "removing twice does nothing");
    }

    #[test]
    fn two_records_may_share_a_name_and_are_told_apart_by_id() {
        let mut book = SnippetBook::new();
        let first = book.create("deploy", "make deploy").expect("created");
        let second = book.create("deploy", "make deploy-prod").expect("created");
        assert_ne!(first, second);
        assert_eq!(book.get(first).map(Snippet::body), Some("make deploy"));
        assert_eq!(
            book.get(second).map(Snippet::body),
            Some("make deploy-prod")
        );
    }

    #[test]
    fn a_saved_library_round_trips_through_json() {
        let mut book = SnippetBook::new();
        book.create("deploy", "make deploy\nobsctl status")
            .expect("created");
        let text = serde_json::to_string_pretty(&book).expect("the library encodes");
        assert!(text.contains("\"version\": 1"), "{text}");
        assert!(!text.to_lowercase().contains("password"), "{text}");
        assert!(!text.to_lowercase().contains("secret"), "{text}");
        let read: SnippetBook = serde_json::from_str(&text).expect("the library decodes");
        assert_eq!(read, book);
        assert_eq!(read.validate(), Ok(()));
    }

    #[test]
    fn a_library_with_a_record_this_build_would_refuse_is_reported() {
        let empty_name = concat!(
            r#"{"version":1,"snippets":[{"id":"#,
            r#""6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"  ","body":"ls"}]}"#
        );
        let book: SnippetBook = serde_json::from_str(empty_name).expect("the document decodes");
        assert!(
            book.validate().is_err(),
            "a name the editor would refuse is refused on load too"
        );

        let repeated = concat!(
            r#"{"version":1,"snippets":["#,
            r#"{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"a","body":"ls"},"#,
            r#"{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"b","body":"pwd"}]}"#
        );
        let book: SnippetBook = serde_json::from_str(repeated).expect("the document decodes");
        assert!(book.validate().is_err());
    }

    #[test]
    fn a_version_this_build_does_not_write_is_reported_with_that_reason() {
        let future = r#"{"version":9,"snippets":[]}"#;
        let book: SnippetBook = serde_json::from_str(future).expect("the document decodes");
        let reason = book
            .validate()
            .expect_err("the version is not this build's");
        assert!(reason.contains("format version 9"), "{reason}");
    }

    #[test]
    fn a_library_without_tags_or_folders_is_written_as_format_1_and_with_them_as_format_2() {
        let mut book = SnippetBook::new();
        let id = book.create("deploy", "make deploy").expect("created");
        assert_eq!(book.effective_version(), SNIPPETS_FORMAT_VERSION);
        let plain = serde_json::to_string(&book).expect("encodes");
        assert!(plain.starts_with(r#"{"version":1,"#), "{plain}");

        book.set_labels(id, [" ops ", "OPS", "", "deploy"], None)
            .expect("labelled");
        assert_eq!(
            book.get(id).map(Snippet::tags),
            Some(&["ops".to_owned(), "deploy".to_owned()][..])
        );
        assert_eq!(book.effective_version(), SNIPPETS_V2_FORMAT_VERSION);
        let tagged = serde_json::to_string(&book).expect("encodes");
        assert!(tagged.starts_with(r#"{"version":2,"#), "{tagged}");
        let back: SnippetBook = serde_json::from_str(&tagged).expect("decodes");
        assert_eq!(back.validate(), Ok(()));
        assert_eq!(back.tags(), vec!["deploy".to_owned(), "ops".to_owned()]);

        let folder = GroupPath::parse("prod/web").expect("path");
        book.set_labels(id, Vec::<String>::new(), Some(folder.clone()))
            .expect("filed");
        assert_eq!(book.effective_version(), SNIPPETS_V2_FORMAT_VERSION);
        assert_eq!(book.folders(), vec![folder]);
        book.set_labels(id, Vec::<String>::new(), None)
            .expect("cleared");
        assert_eq!(
            serde_json::to_string(&book).expect("encodes"),
            plain,
            "clearing the labels writes the format 1 document again"
        );
    }

    #[test]
    fn segmented_send_options_write_format_3_validate_bounds_and_revert_when_cleared() {
        let mut book = SnippetBook::new();
        let id = book
            .create("rollout", "step1\nstep2\nstep3")
            .expect("created");
        let plain = serde_json::to_string(&book).expect("encodes v1");
        assert!(plain.starts_with(r#"{"version":1,"#), "{plain}");
        assert!(!plain.contains("send_mode"), "{plain}");
        assert!(!plain.contains("line_delay_ms"), "{plain}");

        assert_eq!(
            book.set_send_options(
                id,
                SnippetSendMode::LineByLine,
                Some(MAX_SNIPPET_LINE_DELAY_MS + 1),
            ),
            Err(SnippetProblem::LineDelayTooLong {
                max: MAX_SNIPPET_LINE_DELAY_MS
            })
        );
        assert_eq!(book.effective_version(), SNIPPETS_FORMAT_VERSION);

        book.set_send_options(id, SnippetSendMode::LineByLine, Some(300))
            .expect("valid send options");
        assert_eq!(book.effective_version(), SNIPPETS_MAX_FORMAT_VERSION);
        let v3 = serde_json::to_string(&book).expect("encodes v3");
        assert!(v3.starts_with(r#"{"version":3,"#), "{v3}");
        assert!(v3.contains(r#""send_mode":"line_by_line""#), "{v3}");
        assert!(v3.contains(r#""line_delay_ms":300"#), "{v3}");

        let back: SnippetBook = serde_json::from_str(&v3).expect("decodes v3");
        assert_eq!(back.validate(), Ok(()));
        assert_eq!(back, book);
        let saved = back.get(id).expect("snippet");
        assert_eq!(saved.send_mode(), SnippetSendMode::LineByLine);
        assert_eq!(saved.line_delay_ms(), 300);

        // Clearing back to AllAtOnce reverts cleanly to format 1 bytes.
        book.set_send_options(id, SnippetSendMode::AllAtOnce, None)
            .expect("cleared");
        assert_eq!(book.effective_version(), SNIPPETS_FORMAT_VERSION);
        assert_eq!(serde_json::to_string(&book).expect("encodes"), plain);

        // Stored delay past MAX_SNIPPET_LINE_DELAY_MS fails validate().
        let bad_delay = concat!(
            r#"{"version":3,"snippets":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","#,
            r#""name":"a","body":"ls","send_mode":"line_by_line","line_delay_ms":10001}]}"#
        );
        let bad: SnippetBook = serde_json::from_str(bad_delay).expect("decodes");
        assert!(bad.validate().is_err());
    }

    #[test]
    fn unusable_tags_are_refused_and_nothing_changes() {
        let mut book = SnippetBook::new();
        let id = book.create("a", "ls").expect("created");
        assert_eq!(
            book.set_labels(id, ["x".repeat(MAX_SNIPPET_TAG_CHARS + 1)], None),
            Err(SnippetProblem::TagTooLong {
                max: MAX_SNIPPET_TAG_CHARS
            })
        );
        assert_eq!(
            book.set_labels(id, ["a\u{7}"], None),
            Err(SnippetProblem::InvalidTag)
        );
        let many: Vec<String> = (0..=MAX_SNIPPET_TAGS).map(|n| format!("t{n}")).collect();
        assert_eq!(
            book.set_labels(id, many, None),
            Err(SnippetProblem::TooManyTags {
                max: MAX_SNIPPET_TAGS
            })
        );
        assert!(
            book.get(id)
                .is_some_and(|snippet| snippet.tags().is_empty())
        );
    }

    #[test]
    fn a_format_1_document_reads_and_a_newer_one_is_refused_by_validation() {
        let v1 = r#"{"version":1,"snippets":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"a","body":"ls"}]}"#;
        let book: SnippetBook = serde_json::from_str(v1).expect("decodes");
        assert_eq!(book.validate(), Ok(()));
        assert_eq!(serde_json::to_string(&book).expect("encodes"), v1);
        let v4 = r#"{"version":4,"snippets":[]}"#;
        let book: SnippetBook = serde_json::from_str(v4).expect("decodes");
        assert!(book.validate().is_err());
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_template_lists_each_variable_once_with_its_default() {
        let template = parse_template("ssh {{user:root}}@{{host}} && echo {{ host }} {{user}}")
            .expect("valid");
        assert_eq!(
            template.variables(),
            vec![
                TemplateVariable {
                    name: "user".into(),
                    default: Some("root".into())
                },
                TemplateVariable {
                    name: "host".into(),
                    default: None
                },
            ]
        );
        assert!(template.has_variables());
        assert_eq!(
            template.render(&values(&[("host", "web1")])),
            Ok("ssh root@web1 && echo web1 root".to_owned())
        );
        let missing = template
            .render(&values(&[]))
            .expect_err("host has no value");
        assert_eq!(
            missing.kind,
            TemplateErrorKind::MissingValue {
                name: "host".into()
            }
        );
    }

    #[test]
    fn an_escaped_brace_pair_is_literal_and_a_value_is_not_read_again() {
        let template = parse_template(r"echo \{{literal}} {{x}}").expect("valid");
        assert_eq!(template.variables().len(), 1);
        assert_eq!(
            template.render(&values(&[("x", "{{y}}")])),
            Ok("echo {{literal}} {{y}}".to_owned())
        );
        let plain = parse_template("echo 你好 } { done").expect("valid");
        assert!(!plain.has_variables());
        assert_eq!(
            plain.render(&values(&[])),
            Ok("echo 你好 } { done".to_owned())
        );
    }

    #[test]
    fn a_bad_variable_is_reported_where_it_is_and_kept_as_typed() {
        let body = "ls\necho {{}} {{9x}} {{ok:1}} {{open";
        let error = parse_template(body).expect_err("an empty name");
        assert_eq!(error.kind, TemplateErrorKind::EmptyName);
        assert_eq!(&body[error.range.clone()], "{{}}");
        assert_eq!(error.line_column(body), (2, 6));

        let lenient = Template::parse_lenient(body);
        let kinds: Vec<_> = lenient.errors().iter().map(|e| e.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                TemplateErrorKind::EmptyName,
                TemplateErrorKind::InvalidName,
                TemplateErrorKind::Unclosed
            ]
        );
        assert_eq!(
            lenient.render(&values(&[])),
            Ok("ls\necho {{}} {{9x}} 1 {{open".to_owned()),
            "bad fragments are sent as typed"
        );
    }
}
