//! Explicit, user-curated context assembly for Built-in AI Assistant turns (R3, R6).
//!
//! Shellune never reads or uploads terminal scrollback automatically. A request
//! built with an empty [`ExplicitContext`] sends only the user's prompt (and
//! prior conversation turns), containing zero terminal scrollback, host
//! metadata, or secret fields.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shellune_core::redact::redact_sensitive_text;
use shellune_core::{ConnectionRecord, HostConfig, Note, Snippet, looks_binary};

/// Maximum Unicode scalar values retained for a single attached text block
/// before truncating cleanly at a character boundary.
pub const MAX_CONTEXT_CHIP_CHARS: usize = 32_000;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Speaker role in an AI chat conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    /// System instructions.
    System,
    /// User message.
    User,
    /// Assistant reply.
    Assistant,
    /// Tool execution result returned to the model.
    Tool,
}

impl ChatRole {
    /// Wire role identifier used by LLM JSON payloads.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

/// Definition of one built-in tool exposed to the model in Assistant mode (R3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolSpec {
    /// Stable tool name (e.g. `"read_terminal_output"`).
    pub name: String,
    /// Concise description of what the tool does and when to call it.
    pub description: String,
    /// JSON Schema object describing the tool's input arguments.
    pub input_schema: Value,
}

impl AiToolSpec {
    /// Builds a new tool specification.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// One tool call requested by the model during an assistant turn (R3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolCall {
    /// Provider-assigned call identifier used to correlate tool results.
    pub id: String,
    /// Name of the requested tool.
    pub name: String,
    /// Raw JSON arguments string supplied by the model.
    pub arguments: String,
}

impl AiToolCall {
    /// Builds a new tool call record.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }

    /// Parses [`Self::arguments`] as JSON, returning an empty object (`{}`) when
    /// the arguments string is blank.
    ///
    /// # Errors
    ///
    /// Returns [`serde_json::Error`] if [`Self::arguments`] is non-blank and
    /// not valid JSON.
    pub fn parsed_arguments(&self) -> Result<Value, serde_json::Error> {
        let trimmed = self.arguments.trim();
        if trimmed.is_empty() {
            Ok(Value::Object(serde_json::Map::new()))
        } else {
            serde_json::from_str(trimmed)
        }
    }
}

/// One message in a chat conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Speaker role.
    pub role: ChatRole,
    /// Plaintext / Markdown message body (or tool result text for [`ChatRole::Tool`]).
    pub content: String,
    /// Tool calls requested by an assistant turn, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<AiToolCall>,
    /// Correlation identifier answered by a [`ChatRole::Tool`] message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Optional tool name associated with a [`ChatRole::Tool`] message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Whether a [`ChatRole::Tool`] result represents an error or user denial.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// Optional reasoning/thinking text emitted by an assistant turn (for Anthropic replay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Optional cryptographic signature paired with [`Self::thinking`] (Anthropic Messages API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,
    /// Optional image attachments sent alongside a [`ChatRole::User`] turn (multimodal vision).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
}

impl ChatMessage {
    /// Builds a system message.
    #[must_use]
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
            thinking: None,
            thinking_signature: None,
            images: Vec::new(),
        }
    }

    /// Builds a user message.
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
            thinking: None,
            thinking_signature: None,
            images: Vec::new(),
        }
    }

    /// Attaches one or more multimodal images to this message.
    #[must_use]
    pub fn with_images(mut self, images: Vec<ImageAttachment>) -> Self {
        self.images = images;
        self
    }

    /// Builds an assistant message.
    #[must_use]
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            is_error: false,
            thinking: None,
            thinking_signature: None,
            images: Vec::new(),
        }
    }

    /// Builds an assistant message that requested one or more tool calls.
    #[must_use]
    pub fn assistant_with_tool_calls(
        content: impl Into<String>,
        tool_calls: Vec<AiToolCall>,
    ) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            tool_name: None,
            is_error: false,
            thinking: None,
            thinking_signature: None,
            images: Vec::new(),
        }
    }

    /// Attaches signed thinking metadata (Anthropic Extended Thinking) to an assistant turn.
    #[must_use]
    pub fn with_thinking_signature(
        mut self,
        thinking: Option<String>,
        signature: Option<String>,
    ) -> Self {
        self.thinking = thinking.filter(|s| !s.is_empty());
        self.thinking_signature = signature.filter(|s| !s.is_empty());
        self
    }

    /// Builds a tool execution result message correlated to `tool_call_id`.
    #[must_use]
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        tool_name: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            tool_name,
            is_error,
            thinking: None,
            thinking_signature: None,
            images: Vec::new(),
        }
    }
}

/// Maximum encoded image payload bytes accepted for one AI image attachment (8 MiB).
pub const MAX_IMAGE_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum image attachments allowed on a single AI chat turn.
pub const MAX_IMAGES_PER_TURN: usize = 6;

/// One image explicitly pasted or attached to an AI chat turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageAttachment {
    /// MIME type (`image/png`, `image/jpeg`, `image/webp`, or `image/gif`).
    pub media_type: String,
    /// Standard base64-encoded image bytes (without `data:...;base64,` prefix).
    pub base64_data: String,
    /// Pixel width, when decoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Pixel height, when decoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Original encoded byte size.
    #[serde(default)]
    pub byte_len: usize,
    /// Optional short label (e.g. filename or `"Screenshot"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl ImageAttachment {
    /// Returns a `data:<media_type>;base64,<base64_data>` URI for OpenAI APIs.
    #[must_use]
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64_data)
    }

    /// Rough vision token estimate based on image dimensions.
    #[must_use]
    pub fn estimated_tokens(&self) -> u64 {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => {
                (u64::from(w).saturating_mul(u64::from(h)) / 750).clamp(256, 2_048)
            }
            _ => 1_024,
        }
    }
}

/// Desensitized host metadata explicitly attached by the user (R6).
///
/// Only non-sensitive identifying fields are represented: name, protocol,
/// address/device, port, and group. Passwords, private keys, passphrases,
/// usernames, proxy commands, credential ids, and environment variables are
/// structurally absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMetadataContext {
    /// User-visible connection name.
    pub name: String,
    /// Wire protocol name (`ssh`, `rdp`, `vnc`, `serial`, `local`, ...).
    pub protocol: String,
    /// Hostname, IP address, or serial device path, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Numeric TCP port, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Optional group path label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl HostMetadataContext {
    /// Builds desensitized metadata from any saved [`ConnectionRecord`].
    #[must_use]
    pub fn from_connection(record: &ConnectionRecord) -> Self {
        match record {
            ConnectionRecord::Ssh(host) => Self::from_host(host),
            ConnectionRecord::Rdp(rdp) => Self {
                name: rdp.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(rdp.address().to_owned()),
                port: Some(rdp.port().get()),
                group: record.group_text(),
            },
            ConnectionRecord::Vnc(vnc) => Self {
                name: vnc.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(vnc.address().to_owned()),
                port: Some(vnc.port().get()),
                group: record.group_text(),
            },
            ConnectionRecord::Serial(serial) => Self {
                name: serial.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(serial.device().to_owned()),
                port: None,
                group: record.group_text(),
            },
            ConnectionRecord::Telnet(telnet) => Self {
                name: telnet.name().to_owned(),
                protocol: record.protocol().wire_name().to_owned(),
                address: Some(telnet.address().to_owned()),
                port: Some(telnet.port().get()),
                group: record.group_text(),
            },
        }
    }

    /// Builds desensitized metadata from a saved SSH [`HostConfig`].
    #[must_use]
    pub fn from_host(host: &HostConfig) -> Self {
        Self {
            name: host.name().to_owned(),
            protocol: "ssh".to_owned(),
            address: Some(host.address().to_owned()),
            port: Some(host.port().get()),
            group: host.group_text(),
        }
    }
}

/// One OSC 133/633 terminal command block explicitly attached by the user (R6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandBlockContext {
    /// Command text captured for this block.
    pub command: String,
    /// Captured command output.
    pub output: String,
    /// Exit code reported by the shell, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Working directory reported by the shell, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// User explicitly chose to send this block without secret redaction (R5).
    #[serde(default, skip_serializing_if = "is_false")]
    pub unredacted: bool,
}

/// One Runbook note explicitly attached by the user (R3, R6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteContext {
    /// Note title.
    pub title: String,
    /// Optional note tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Markdown body.
    pub body: String,
}

impl NoteContext {
    /// Builds a [`NoteContext`] from a [`Note`].
    #[must_use]
    pub fn from_note(note: &Note) -> Self {
        Self {
            title: note.title().to_owned(),
            tags: note.tags().to_vec(),
            body: note.body().to_owned(),
        }
    }
}

/// Origin of an explicitly attached `@file` context chip (R5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileContextSource {
    /// File read from the local filesystem.
    #[default]
    Local,
    /// File read from a remote host over multiplexed SFTP.
    Sftp,
}

impl FileContextSource {
    /// Short lowercase source label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Sftp => "sftp",
        }
    }
}

/// Validation failure when constructing a [`FileContext`] from raw file content (R5).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FileContextError {
    /// The file path is blank or contains NUL bytes.
    #[error("file path must not be empty or contain NUL bytes")]
    InvalidPath,
    /// The payload contains NUL bytes or invalid UTF-8 and cannot be attached as text.
    #[error("file '{path}' appears to be binary and cannot be attached as text context")]
    BinaryFile {
        /// Path of the rejected file.
        path: String,
    },
}

/// One text file or file excerpt explicitly attached by the user via `@file` (R5).
///
/// Binary payloads are rejected on construction, large text payloads are capped
/// cleanly to [`MAX_CONTEXT_CHIP_CHARS`] with [`Self::truncated`] recorded, and
/// sensitive values are redacted by default unless the user explicitly lifts
/// redaction via [`Self::unredacted`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContext {
    /// Local or remote SFTP file path.
    pub path: String,
    /// Optional session or host label (e.g. `"prod-web-01"` for SFTP files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    /// Whether the file came from the local filesystem or remote SFTP.
    #[serde(default)]
    pub source: FileContextSource,
    /// UTF-8 text content (capped to [`MAX_CONTEXT_CHIP_CHARS`]).
    pub content: String,
    /// Total file size in bytes before truncation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// Whether the file content was truncated to fit the context chip budget.
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// User explicitly chose to send this file without secret redaction (R5).
    #[serde(default, skip_serializing_if = "is_false")]
    pub unredacted: bool,
}

impl FileContext {
    /// Builds a [`FileContext`] from raw bytes, rejecting binary payloads (NUL
    /// bytes or invalid UTF-8) and capping content at [`MAX_CONTEXT_CHIP_CHARS`].
    ///
    /// # Errors
    ///
    /// Returns [`FileContextError::InvalidPath`] if `path` is blank or contains
    /// NUL bytes, or [`FileContextError::BinaryFile`] if `bytes` appears to be
    /// binary.
    pub fn from_bytes(
        path: impl Into<String>,
        source: FileContextSource,
        session_label: Option<String>,
        bytes: &[u8],
    ) -> Result<Self, FileContextError> {
        Self::from_bytes_with_limit(path, source, session_label, bytes, MAX_CONTEXT_CHIP_CHARS)
    }

    /// Builds a [`FileContext`] from raw bytes with an explicit character cap
    /// (clamped to [`MAX_CONTEXT_CHIP_CHARS`]).
    ///
    /// # Errors
    ///
    /// Returns [`FileContextError::InvalidPath`] if `path` is blank or contains
    /// NUL bytes, or [`FileContextError::BinaryFile`] if `bytes` appears to be
    /// binary.
    pub fn from_bytes_with_limit(
        path: impl Into<String>,
        source: FileContextSource,
        session_label: Option<String>,
        bytes: &[u8],
        max_chars: usize,
    ) -> Result<Self, FileContextError> {
        let path = validate_file_path(path.into())?;
        if looks_binary(bytes) {
            return Err(FileContextError::BinaryFile { path });
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| FileContextError::BinaryFile { path: path.clone() })?;
        let total_bytes = u64::try_from(bytes.len()).ok();
        Self::from_text_with_limit(
            path,
            source,
            session_label,
            text,
            total_bytes,
            false,
            max_chars,
        )
    }

    /// Builds a [`FileContext`] from UTF-8 text, rejecting NUL bytes and capping
    /// content at [`MAX_CONTEXT_CHIP_CHARS`].
    ///
    /// # Errors
    ///
    /// Returns [`FileContextError::InvalidPath`] if `path` is blank or contains
    /// NUL bytes, or [`FileContextError::BinaryFile`] if `text` contains NUL bytes.
    pub fn from_text(
        path: impl Into<String>,
        source: FileContextSource,
        session_label: Option<String>,
        text: &str,
        total_bytes: Option<u64>,
        already_truncated: bool,
    ) -> Result<Self, FileContextError> {
        Self::from_text_with_limit(
            path,
            source,
            session_label,
            text,
            total_bytes,
            already_truncated,
            MAX_CONTEXT_CHIP_CHARS,
        )
    }

    /// Builds a [`FileContext`] from UTF-8 text with an explicit character cap
    /// (clamped to [`MAX_CONTEXT_CHIP_CHARS`]).
    ///
    /// # Errors
    ///
    /// Returns [`FileContextError::InvalidPath`] if `path` is blank or contains
    /// NUL bytes, or [`FileContextError::BinaryFile`] if `text` contains NUL bytes.
    pub fn from_text_with_limit(
        path: impl Into<String>,
        source: FileContextSource,
        session_label: Option<String>,
        text: &str,
        total_bytes: Option<u64>,
        already_truncated: bool,
        max_chars: usize,
    ) -> Result<Self, FileContextError> {
        let path = validate_file_path(path.into())?;
        if text.contains('\0') {
            return Err(FileContextError::BinaryFile { path });
        }
        let cap = max_chars.clamp(1, MAX_CONTEXT_CHIP_CHARS);
        let (content, clipped) = take_chars_checked(text, cap);
        Ok(Self {
            path,
            session_label: session_label
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            source,
            content,
            total_bytes: total_bytes.or_else(|| u64::try_from(text.len()).ok()),
            truncated: already_truncated || clipped,
            unredacted: false,
        })
    }
}

fn validate_file_path(raw: String) -> Result<String, FileContextError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(FileContextError::InvalidPath);
    }
    Ok(trimmed.to_owned())
}

/// Scope of a structured `@monitor` context chip (R5, R10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorContextKind {
    /// Overall host resource snapshot (CPU, memory, disk, network).
    #[default]
    Overview,
    /// Process list or one focused process entry.
    Processes,
    /// Container list, live stats, or one focused container.
    Containers,
    /// Listening ports / network connections snapshot.
    Ports,
    /// System services snapshot or one focused service unit.
    Services,
}

impl MonitorContextKind {
    /// Short display label used in chip summaries and prompt headings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Processes => "Processes",
            Self::Containers => "Containers",
            Self::Ports => "Ports",
            Self::Services => "Services",
        }
    }
}

/// One structured system monitor snapshot explicitly attached via `@monitor` (R5, R10).
///
/// Monitor summaries may include process command lines or container metadata, so
/// they are secret-redacted by default unless lifted via [`Self::unredacted`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorContext {
    /// Target session or host label (e.g. `"prod-web-01"` or `"Local"`).
    pub session_label: String,
    /// Category of monitor data represented in [`Self::summary`].
    #[serde(default)]
    pub scope: MonitorContextKind,
    /// Optional short focus label (e.g. `"nginx (pid 412)"` or `"api-container"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// Capture timestamp in Unix milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Structured text or JSON summary of the captured monitor data.
    pub summary: String,
    /// User explicitly chose to send this snapshot without secret redaction (R5).
    #[serde(default, skip_serializing_if = "is_false")]
    pub unredacted: bool,
}

/// One saved command snippet explicitly attached via `@snippet` (R5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetContext {
    /// Snippet display name.
    pub name: String,
    /// Optional snippet folder path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Optional tags attached to the snippet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Command template body.
    pub body: String,
}

impl SnippetContext {
    /// Builds a [`SnippetContext`] from a saved [`Snippet`].
    #[must_use]
    pub fn from_snippet(snippet: &Snippet) -> Self {
        Self {
            name: snippet.name().to_owned(),
            folder: snippet.folder().map(ToString::to_string),
            tags: snippet.tags().to_vec(),
            body: snippet.body().to_owned(),
        }
    }
}

/// One visible, removable context chip attached to an AI turn (R3, R5, R6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextChip {
    /// Text explicitly selected by the user in a terminal pane.
    SelectedTerminalText {
        /// Optional short display label (e.g. session name).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Exact selected terminal text.
        text: String,
        /// User explicitly chose to send this chip without secret redaction (R5).
        #[serde(default, skip_serializing_if = "is_false")]
        unredacted: bool,
    },
    /// Recent terminal scrollback lines explicitly attached by the user.
    RecentTerminalOutput {
        /// Optional short display label (e.g. session name).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        /// Line count captured from the terminal buffer.
        lines: usize,
        /// Captured terminal output text.
        text: String,
        /// User explicitly chose to send this chip without secret redaction (R5).
        #[serde(default, skip_serializing_if = "is_false")]
        unredacted: bool,
    },
    /// One explicitly attached OSC 133/633 command block.
    CommandBlock(CommandBlockContext),
    /// Desensitized metadata for the active host.
    HostMetadata(HostMetadataContext),
    /// An explicitly attached Runbook note.
    Note(NoteContext),
    /// An explicitly attached local or remote SFTP text file (`@file`, R5).
    File(FileContext),
    /// An explicitly attached structured system monitor snapshot (`@monitor`, R5, R10).
    Monitor(MonitorContext),
    /// An explicitly attached saved command snippet (`@snippet`, R5).
    Snippet(SnippetContext),
    /// An image explicitly pasted or attached by the user for multimodal vision models.
    Image(ImageAttachment),
}

impl ContextChip {
    /// Short single-line summary suitable for rendering a removable chip pill.
    #[must_use]
    pub fn summary_label(&self) -> String {
        match self {
            Self::SelectedTerminalText { label, text, .. } => {
                if let Some(label) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return label.to_owned();
                }
                let lines = text.lines().count().max(1);
                format!("Selection ({lines} lines)")
            }
            Self::RecentTerminalOutput {
                label, lines, text, ..
            } => {
                let count = (*lines).max(text.lines().count().max(1));
                if let Some(label) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{label} ({count} lines)")
                } else {
                    format!("Recent output ({count} lines)")
                }
            }
            Self::CommandBlock(block) => {
                // Labels are also persisted in history and shown in tooltips. Scrub the
                // complete command before shortening it, even when the user opted
                // to share original text for this turn.
                let safe = redact_sensitive_text(&block.command, &[]).text;
                let first = safe.lines().next().unwrap_or("").trim();
                if first.is_empty() {
                    "Command block".to_owned()
                } else {
                    truncate_inline(first, 40)
                }
            }
            Self::HostMetadata(host) => format!("Host: {}", host.name),
            Self::Note(note) => format!("Note: {}", note.title),
            Self::File(file) => {
                let name = file_basename(&file.path);
                format!("File: {}", truncate_inline(name, 40))
            }
            Self::Monitor(monitor) => {
                let session = monitor.session_label.trim();
                if let Some(focus) = monitor
                    .focus
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let safe = redact_sensitive_text(focus, &[]).text;
                    let focus = safe.lines().next().unwrap_or_default();
                    if session.is_empty() {
                        format!("Monitor: {}", truncate_inline(focus, 40))
                    } else {
                        format!(
                            "Monitor ({}): {}",
                            truncate_inline(session, 20),
                            truncate_inline(focus, 28)
                        )
                    }
                } else if session.is_empty() {
                    format!("Monitor: {}", monitor.scope.label())
                } else {
                    format!(
                        "Monitor: {} ({})",
                        truncate_inline(session, 24),
                        monitor.scope.label()
                    )
                }
            }
            Self::Snippet(snippet) => {
                let name = snippet.name.trim();
                if name.is_empty() {
                    "Snippet".to_owned()
                } else {
                    format!("Snippet: {}", truncate_inline(name, 40))
                }
            }
            Self::Image(img) => {
                let base = img
                    .label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Image");
                match (img.width, img.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => {
                        format!("{} ({w}×{h})", truncate_inline(base, 28))
                    }
                    _ => truncate_inline(base, 40),
                }
            }
        }
    }

    /// Whether this chip carries terminal-originated text (selection, recent
    /// output, command blocks) (R5).
    #[must_use]
    pub const fn is_terminal_text(&self) -> bool {
        matches!(
            self,
            Self::SelectedTerminalText { .. }
                | Self::RecentTerminalOutput { .. }
                | Self::CommandBlock(_)
        )
    }

    /// Whether this chip is subject to pre-send secret redaction by default
    /// (terminal text, command blocks, attached files, and monitor snapshots) (R5).
    #[must_use]
    pub const fn is_redactable(&self) -> bool {
        matches!(
            self,
            Self::SelectedTerminalText { .. }
                | Self::RecentTerminalOutput { .. }
                | Self::CommandBlock(_)
                | Self::File(_)
                | Self::Monitor(_)
        )
    }

    /// Whether the user explicitly lifted redaction for this chip (R5).
    ///
    /// Always `false` for chips that are never redacted (host metadata, notes, snippets).
    #[must_use]
    pub const fn is_unredacted(&self) -> bool {
        match self {
            Self::SelectedTerminalText { unredacted, .. }
            | Self::RecentTerminalOutput { unredacted, .. } => *unredacted,
            Self::CommandBlock(block) => block.unredacted,
            Self::File(file) => file.unredacted,
            Self::Monitor(monitor) => monitor.unredacted,
            Self::HostMetadata(_) | Self::Note(_) | Self::Snippet(_) | Self::Image(_) => false,
        }
    }

    /// Lifts (`true`) or restores (`false`) redaction for a redactable chip.
    ///
    /// Returns `false` (and changes nothing) for chips that are never redacted.
    pub fn set_unredacted(&mut self, value: bool) -> bool {
        match self {
            Self::SelectedTerminalText { unredacted, .. }
            | Self::RecentTerminalOutput { unredacted, .. } => {
                *unredacted = value;
                true
            }
            Self::CommandBlock(block) => {
                block.unredacted = value;
                true
            }
            Self::File(file) => {
                file.unredacted = value;
                true
            }
            Self::Monitor(monitor) => {
                monitor.unredacted = value;
                true
            }
            Self::HostMetadata(_) | Self::Note(_) | Self::Snippet(_) | Self::Image(_) => false,
        }
    }

    /// Whether rendering with the global `redact` switch scrubs this chip.
    #[must_use]
    pub const fn redacts_with(&self, redact: bool) -> bool {
        redact && self.is_redactable() && !self.is_unredacted()
    }

    /// Number of secret spans that would be replaced when this chip is rendered
    /// with redaction applied, ignoring [`Self::is_unredacted`] so previews can
    /// show the count even after the user lifted redaction (R5).
    #[must_use]
    pub fn redaction_count(&self) -> usize {
        match self {
            Self::SelectedTerminalText { text, .. } | Self::RecentTerminalOutput { text, .. } => {
                redact_sensitive_text(text, &[]).count
            }
            Self::CommandBlock(block) => {
                redact_sensitive_text(&block.command, &[]).count
                    + redact_sensitive_text(&block.output, &[]).count
            }
            Self::File(file) => redact_sensitive_text(&file.content, &[]).count,
            Self::Monitor(monitor) => {
                let focus_hits = monitor
                    .focus
                    .as_deref()
                    .map_or(0, |focus| redact_sensitive_text(focus, &[]).count);
                redact_sensitive_text(&monitor.summary, &[]).count + focus_hits
            }
            Self::HostMetadata(_) | Self::Note(_) | Self::Snippet(_) | Self::Image(_) => 0,
        }
    }

    /// Formats this chip as a self-contained Markdown section for the LLM prompt
    /// without any redaction (the raw text the user attached).
    #[must_use]
    pub fn render_block(&self) -> String {
        self.render_block_with(false)
    }

    /// Formats this chip as a self-contained Markdown section for the LLM prompt.
    ///
    /// When `redact` is `true`, redactable chips (terminal text, command blocks,
    /// attached files, and monitor snapshots) not marked
    /// [`unredacted`](Self::is_unredacted) have secrets replaced with
    /// [`REDACTED_PLACEHOLDER`] before truncation (R5). Host metadata, notes,
    /// and snippets are rendered unchanged.
    #[must_use]
    pub fn render_block_with(&self, redact: bool) -> String {
        self.render_section(redact, false)
    }

    /// The content shown when reviewing an attachment, with the same truncation
    /// and redaction as the prompt, without Markdown wrappers and metadata.
    /// Host metadata is itself the content. Images are sent separately.
    #[must_use]
    pub fn preview_body_with(&self, redact: bool) -> String {
        self.render_section(redact, true)
    }

    fn render_section(&self, redact: bool, body_only: bool) -> String {
        let scrub = self.redacts_with(redact);
        match self {
            Self::SelectedTerminalText { label, text, .. } => {
                let heading = match label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(label) => format!("### Selected Terminal Text ({label})"),
                    None => "### Selected Terminal Text".to_owned(),
                };
                let bounded = truncate_block(&maybe_redact(text, scrub), MAX_CONTEXT_CHIP_CHARS);
                if body_only {
                    return bounded;
                }
                format!("{heading}\n```text\n{bounded}\n```")
            }
            Self::RecentTerminalOutput { label, text, .. } => {
                let heading = match label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(label) => format!("### Recent Terminal Output ({label})"),
                    None => "### Recent Terminal Output".to_owned(),
                };
                let bounded = truncate_block(&maybe_redact(text, scrub), MAX_CONTEXT_CHIP_CHARS);
                if body_only {
                    return bounded;
                }
                format!("{heading}\n```text\n{bounded}\n```")
            }
            Self::CommandBlock(block) => {
                let bounded =
                    |text: &str| truncate_block(&maybe_redact(text, scrub), MAX_CONTEXT_CHIP_CHARS);
                let command = (!block.command.trim().is_empty()).then(|| bounded(&block.command));
                let output = (!block.output.is_empty()).then(|| bounded(&block.output));
                if body_only {
                    return match (command, output) {
                        (Some(cmd), Some(text)) => format!("{cmd}\n{text}"),
                        (cmd, text) => cmd.or(text).unwrap_or_default(),
                    };
                }
                let mut out = String::from("### Command Block\n");
                if let Some(cwd) = block
                    .cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str("- Working directory: ");
                    out.push_str(cwd);
                    out.push('\n');
                }
                if let Some(code) = block.exit_code {
                    out.push_str(&format!("- Exit code: {code}\n"));
                }
                if let Some(cmd) = command {
                    out.push_str("Command:\n```sh\n");
                    out.push_str(&cmd);
                    out.push_str("\n```\n");
                }
                if let Some(output) = output {
                    out.push_str("Output:\n```text\n");
                    out.push_str(&output);
                    out.push_str("\n```");
                } else {
                    out.push_str("Output: (empty)");
                }
                out
            }
            Self::HostMetadata(host) => {
                let mut out = String::from("### Host Metadata (Desensitized)\n");
                out.push_str(&format!("- Name: {}\n", host.name));
                out.push_str(&format!("- Protocol: {}\n", host.protocol));
                if let Some(address) = host
                    .address
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(&format!("- Address: {address}\n"));
                }
                if let Some(port) = host.port {
                    out.push_str(&format!("- Port: {port}\n"));
                }
                if let Some(group) = host
                    .group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(&format!("- Group: {group}\n"));
                }
                out.trim_end().to_owned()
            }
            Self::Note(note) => {
                let mut out = format!("### Runbook Note: {}\n", note.title);
                if !note.tags.is_empty() {
                    out.push_str(&format!("- Tags: {}\n", note.tags.join(", ")));
                }
                let body = truncate_block(&note.body, MAX_CONTEXT_CHIP_CHARS);
                if body_only {
                    return body;
                }
                out.push_str(&body);
                out
            }
            Self::File(file) => {
                let mut out = match file
                    .session_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(session) => format!(
                        "### Attached File: {} ({}, {})\n",
                        file.path,
                        file.source.label(),
                        session
                    ),
                    None => format!(
                        "### Attached File: {} ({})\n",
                        file.path,
                        file.source.label()
                    ),
                };
                if let Some(total_bytes) = file.total_bytes {
                    out.push_str(&format!("- Size: {total_bytes} bytes\n"));
                }
                let scrubbed = maybe_redact(&file.content, scrub);
                let (mut bounded, clipped_now) =
                    take_chars_checked(&scrubbed, MAX_CONTEXT_CHIP_CHARS);
                let was_truncated = file.truncated || clipped_now;
                if was_truncated {
                    out.push_str(&format!(
                        "- Truncated: yes (capped at {MAX_CONTEXT_CHIP_CHARS} chars)\n"
                    ));
                    bounded.push_str("\n...[truncated]");
                }
                if body_only {
                    return bounded;
                }
                out.push_str("```text\n");
                out.push_str(&bounded);
                out.push_str("\n```");
                out
            }
            Self::Monitor(monitor) => {
                let session = monitor.session_label.trim();
                let mut out = if session.is_empty() {
                    format!("### System Monitor Snapshot ({})\n", monitor.scope.label())
                } else {
                    format!(
                        "### System Monitor Snapshot ({} - {session})\n",
                        monitor.scope.label()
                    )
                };
                if let Some(focus) = monitor
                    .focus
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let focus_text = maybe_redact(focus, scrub);
                    out.push_str(&format!("- Focus: {focus_text}\n"));
                }
                if let Some(ts) = monitor.captured_at_ms {
                    out.push_str(&format!("- Captured at (ms): {ts}\n"));
                }
                let bounded = truncate_block(
                    &maybe_redact(&monitor.summary, scrub),
                    MAX_CONTEXT_CHIP_CHARS,
                );
                if body_only {
                    return bounded;
                }
                out.push_str("```text\n");
                out.push_str(&bounded);
                out.push_str("\n```");
                out
            }
            Self::Snippet(snippet) => {
                let mut out = format!("### Saved Snippet: {}\n", snippet.name);
                if let Some(folder) = snippet
                    .folder
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(&format!("- Folder: {folder}\n"));
                }
                if !snippet.tags.is_empty() {
                    out.push_str(&format!("- Tags: {}\n", snippet.tags.join(", ")));
                }
                let body = truncate_block(&snippet.body, MAX_CONTEXT_CHIP_CHARS);
                if body_only {
                    return body;
                }
                out.push_str("```sh\n");
                out.push_str(&body);
                out.push_str("\n```");
                out
            }
            Self::Image(img) => {
                let dims = match (img.width, img.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => format!("{w}×{h}"),
                    _ => "unknown dimensions".to_owned(),
                };
                let kb = img.byte_len.div_ceil(1024);
                format!(
                    "### Attached Image: {}\n- Format: {} ({dims}, ~{kb} KiB)",
                    self.summary_label(),
                    img.media_type
                )
            }
        }
    }
}

/// Ordered collection of user-attached context chips for one AI turn (R6).
///
/// Empty by default; nothing is ever implicitly attached.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplicitContext {
    chips: Vec<ContextChip>,
}

impl ExplicitContext {
    /// Creates an empty context with zero chips.
    #[must_use]
    pub fn new() -> Self {
        Self { chips: Vec::new() }
    }

    /// Whether no context chips are attached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chips.is_empty()
    }

    /// Number of attached context chips.
    #[must_use]
    pub fn len(&self) -> usize {
        self.chips.len()
    }

    /// All attached chips in attachment order.
    #[must_use]
    pub fn chips(&self) -> &[ContextChip] {
        &self.chips
    }

    /// Appends one chip.
    pub fn push(&mut self, chip: ContextChip) {
        self.chips.push(chip);
    }

    /// Builder-style chip attachment.
    #[must_use]
    pub fn with_chip(mut self, chip: ContextChip) -> Self {
        self.push(chip);
        self
    }

    /// Removes the chip at `index`, returning it if in bounds.
    pub fn remove(&mut self, index: usize) -> Option<ContextChip> {
        (index < self.chips.len()).then(|| self.chips.remove(index))
    }

    /// Removes all attached chips.
    pub fn clear(&mut self) {
        self.chips.clear();
    }

    /// Lifts or restores redaction for the chip at `index` (R5).
    ///
    /// Returns `false` when `index` is out of bounds or the chip is never redacted.
    pub fn set_unredacted(&mut self, index: usize, value: bool) -> bool {
        self.chips
            .get_mut(index)
            .is_some_and(|chip| chip.set_unredacted(value))
    }

    /// Total secret spans replaced when rendering with the global `redact`
    /// switch, honoring per-chip [`ContextChip::is_unredacted`] (R5).
    #[must_use]
    pub fn redaction_count(&self, redact: bool) -> usize {
        self.chips
            .iter()
            .filter(|chip| chip.redacts_with(redact))
            .map(ContextChip::redaction_count)
            .sum()
    }

    /// All attached multimodal images in attachment order.
    #[must_use]
    pub fn images(&self) -> Vec<ImageAttachment> {
        self.chips
            .iter()
            .filter_map(|chip| match chip {
                ContextChip::Image(img) => Some(img.clone()),
                _ => None,
            })
            .collect()
    }

    /// Renders all attached text context chips into a single Markdown section, or returns
    /// `None` when no text chips are attached.
    ///
    /// Image chips are transmitted out-of-band as structured multimodal image parts on
    /// [`ChatMessage::images`] rather than dumping base64 into the text prompt.
    ///
    /// `redact` is the global pre-send redaction switch (R5); see
    /// [`ContextChip::render_block_with`].
    #[must_use]
    pub fn render_for_prompt(&self, redact: bool) -> Option<String> {
        let mut sections = Vec::new();
        for chip in &self.chips {
            if matches!(chip, ContextChip::Image(_)) {
                continue;
            }
            sections.push(chip.render_block_with(redact));
        }
        if sections.is_empty() {
            return None;
        }
        Some(format!(
            "Attached context (explicitly selected by the user):\n\n{}",
            sections.join("\n\n")
        ))
    }
}

/// Assembles the user turn content from the user's `prompt` and explicitly
/// attached `context`.
///
/// When `context` is empty, `prompt` is returned unchanged with zero injected
/// terminal scrollback or metadata. `redact` is the global pre-send redaction
/// switch (R5); the same function serves fresh turns and history rebuilds so
/// both produce identical wire text.
#[must_use]
pub fn assemble_user_prompt(prompt: &str, context: &ExplicitContext, redact: bool) -> String {
    let trimmed = prompt.trim();
    match context.render_for_prompt(redact) {
        None => trimmed.to_owned(),
        Some(rendered) if trimmed.is_empty() => rendered,
        Some(rendered) => format!("{rendered}\n\nUser request:\n{trimmed}"),
    }
}

fn maybe_redact(text: &str, scrub: bool) -> String {
    if scrub {
        redact_sensitive_text(text, &[]).text
    } else {
        text.to_owned()
    }
}

fn truncate_inline(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let mut taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        // Keep a redaction marker legible when it straddles the display limit.
        if let Some(start) = taken.rfind('<')
            && text[start..].starts_with(shellune_core::redact::REDACTED_PLACEHOLDER)
            && !taken[start..].contains('>')
        {
            taken.truncate(start);
            taken.push_str(shellune_core::redact::REDACTED_PLACEHOLDER);
        }
        format!("{taken}…")
    } else {
        taken
    }
}

fn truncate_block(text: &str, max_chars: usize) -> String {
    let (taken, truncated) = take_chars_checked(text, max_chars);
    if truncated {
        format!("{taken}\n...[truncated]")
    } else {
        taken
    }
}

fn take_chars_checked(text: &str, max_chars: usize) -> (String, bool) {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    (taken, chars.next().is_some())
}

fn file_basename(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or_else(|| path.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::redact::REDACTED_PLACEHOLDER;
    use shellune_core::{HostConfig, NoteBook, NoteScope};

    const SK_KEY: &str = "sk-proj-AbCdEf0123456789XyZaBcDeF";
    const PEM: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\nQyNTUxOQAAACBmZWVkZmFjZWRlYWRiZWVm\n-----END OPENSSH PRIVATE KEY-----";
    const PEM_BODY: &str = "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ";

    fn secret_context(unredacted: bool) -> ExplicitContext {
        ExplicitContext::new()
            .with_chip(ContextChip::SelectedTerminalText {
                label: None,
                text: format!("export OPENAI_KEY={SK_KEY}"),
                unredacted,
            })
            .with_chip(ContextChip::RecentTerminalOutput {
                label: None,
                lines: 4,
                text: format!("$ cat id_ed25519\n{PEM}\n"),
                unredacted,
            })
            .with_chip(ContextChip::CommandBlock(CommandBlockContext {
                command: format!("curl -H 'Authorization: Bearer {SK_KEY}' https://api"),
                output: format!("echoed {SK_KEY}"),
                exit_code: Some(1),
                cwd: None,
                unredacted,
            }))
    }

    #[test]
    fn attachment_titles_stay_scrubbed_even_for_one_time_originals() {
        for send_original in [false, true] {
            let context = secret_context(send_original);
            let command = &context.chips()[2];
            let label = command.summary_label();
            assert!(!label.contains(&SK_KEY[..7]), "{label}");
            assert!(label.contains(REDACTED_PLACEHOLDER), "{label}");
            for chip in context.chips() {
                let body = chip.preview_body_with(true);
                assert!(!body.contains("###"));
                assert_eq!(body.contains(REDACTED_PLACEHOLDER), !send_original);
                let wire = chip.render_block_with(true);
                for line in body.lines() {
                    assert!(wire.contains(line));
                }
            }
        }
    }

    #[test]
    fn preview_matches_the_full_attachment_including_the_truncation_marker() {
        let chip = ContextChip::SelectedTerminalText {
            label: None,
            text: "测".repeat(MAX_CONTEXT_CHIP_CHARS + 1),
            unredacted: false,
        };
        let preview = chip.preview_body_with(true);
        assert_eq!(preview.matches('测').count(), MAX_CONTEXT_CHIP_CHARS);
        assert!(preview.ends_with("...[truncated]"));
        assert!(chip.render_block_with(true).contains(&preview));
    }

    #[test]
    fn redaction_scrubs_sk_keys_and_pem_private_keys_from_terminal_chips() {
        let ctx = secret_context(false);
        let assembled = assemble_user_prompt("why?", &ctx, true);
        assert!(!assembled.contains(SK_KEY), "{assembled}");
        assert!(!assembled.contains(PEM_BODY), "{assembled}");
        assert!(assembled.contains(REDACTED_PLACEHOLDER), "{assembled}");
        assert!(assembled.contains("curl -H"), "{assembled}");
        assert!(assembled.contains("why?"), "{assembled}");
        assert!(
            ctx.redaction_count(true) >= 4,
            "{}",
            ctx.redaction_count(true)
        );
        assert_eq!(ctx.redaction_count(false), 0);
        for chip in ctx.chips() {
            assert!(chip.redaction_count() >= 1, "{chip:?}");
        }
    }

    #[test]
    fn unredacted_chips_and_disabled_switch_send_original_text() {
        let lifted = secret_context(true);
        let assembled = assemble_user_prompt("why?", &lifted, true);
        assert!(assembled.contains(SK_KEY), "{assembled}");
        assert!(assembled.contains(PEM_BODY), "{assembled}");
        assert_eq!(lifted.redaction_count(true), 0);
        // Per-chip count still reports what would have been hidden.
        assert!(lifted.chips()[0].redaction_count() >= 1);

        let off = secret_context(false);
        let assembled_off = assemble_user_prompt("why?", &off, false);
        assert!(assembled_off.contains(SK_KEY), "{assembled_off}");
        assert!(assembled_off.contains(PEM_BODY), "{assembled_off}");
        assert!(!assembled_off.contains(REDACTED_PLACEHOLDER));
    }

    #[test]
    fn url_userinfo_passwords_are_scrubbed_but_user_and_host_are_kept() {
        let chip = |unredacted| {
            ExplicitContext::new().with_chip(ContextChip::SelectedTerminalText {
                label: None,
                text: "$ git clone https://bob:s3cretPass@github.com/x/y.git\n\
                       $ echo $DATABASE_URL\n\
                       DATABASE_URL=postgres://admin:hunter2@db:5432/app"
                    .to_owned(),
                unredacted,
            })
        };

        let redacted = chip(false);
        let assembled = assemble_user_prompt("clone fails", &redacted, true);
        assert!(!assembled.contains("s3cretPass"), "{assembled}");
        assert!(!assembled.contains("hunter2"), "{assembled}");
        assert!(
            assembled.contains("https://bob:") && assembled.contains("@github.com/x/y.git"),
            "{assembled}"
        );
        assert!(
            assembled.contains("postgres://admin:") && assembled.contains("@db:5432/app"),
            "{assembled}"
        );
        assert!(assembled.contains(REDACTED_PLACEHOLDER), "{assembled}");
        assert!(
            redacted.redaction_count(true) >= 2,
            "{}",
            redacted.redaction_count(true)
        );
        assert!(redacted.chips()[0].redaction_count() >= 2);

        let lifted = chip(true);
        let assembled_lifted = assemble_user_prompt("clone fails", &lifted, true);
        assert!(
            assembled_lifted.contains("s3cretPass"),
            "{assembled_lifted}"
        );
        assert!(assembled_lifted.contains("hunter2"), "{assembled_lifted}");
        assert_eq!(lifted.redaction_count(true), 0);
    }

    #[test]
    fn set_unredacted_lifts_only_the_targeted_terminal_chip() {
        let mut ctx =
            secret_context(false).with_chip(ContextChip::HostMetadata(HostMetadataContext {
                name: "h".to_owned(),
                protocol: "ssh".to_owned(),
                address: None,
                port: None,
                group: None,
            }));
        assert!(ctx.set_unredacted(0, true));
        assert!(
            !ctx.set_unredacted(3, true),
            "host metadata is never redacted"
        );
        assert!(!ctx.set_unredacted(9, true), "out of bounds");
        let rendered = ctx.render_for_prompt(true).expect("chips");
        assert!(rendered.contains(&format!("export OPENAI_KEY={SK_KEY}")));
        assert!(!rendered.contains(PEM_BODY));
        assert!(!rendered.contains(&format!("echoed {SK_KEY}")));
        assert!(ctx.set_unredacted(0, false));
        assert!(!ctx.render_for_prompt(true).expect("chips").contains(SK_KEY));
    }

    #[test]
    fn history_rebuild_from_serialized_chips_matches_fresh_assembly() {
        for unredacted in [false, true] {
            let ctx = secret_context(unredacted);
            let json = serde_json::to_string(&ctx).expect("serialize");
            let restored: ExplicitContext = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(restored, ctx);
            for redact in [false, true] {
                assert_eq!(
                    assemble_user_prompt("again", &restored, redact),
                    assemble_user_prompt("again", &ctx, redact)
                );
            }
        }
    }

    #[test]
    fn legacy_chip_json_without_unredacted_defaults_to_redacted() {
        let legacy = r#"{"chips":[
            {"kind":"selected_terminal_text","text":"a"},
            {"kind":"recent_terminal_output","lines":1,"text":"b"},
            {"kind":"command_block","command":"c","output":"d"}
        ]}"#;
        let ctx: ExplicitContext = serde_json::from_str(legacy).expect("legacy json");
        assert_eq!(ctx.len(), 3);
        assert!(ctx.chips().iter().all(|chip| !chip.is_unredacted()));
        // Default false is not serialized, so old files round-trip byte-identically.
        let json = serde_json::to_string(&ctx).expect("serialize");
        assert!(!json.contains("unredacted"), "{json}");
    }

    #[test]
    fn empty_context_returns_verbatim_prompt_with_no_extra_sections() {
        let context = ExplicitContext::new();
        assert!(context.is_empty());
        assert_eq!(context.render_for_prompt(true), None);
        assert_eq!(
            assemble_user_prompt("  How do I inspect listening ports?  ", &context, true),
            "How do I inspect listening ports?"
        );
    }

    #[test]
    fn host_metadata_desensitizes_connection_and_omits_credentials() {
        let mut host =
            HostConfig::new("prod-web-01", "10.20.30.40", 2222, "root-admin").expect("valid host");
        host.set_identity_file(Some("/home/alice/.ssh/id_secret_prod"));
        host.set_group(Some("Production/Web"));
        let record = ConnectionRecord::Ssh(host);
        let meta = HostMetadataContext::from_connection(&record);
        let rendered = ContextChip::HostMetadata(meta).render_block();

        assert!(rendered.contains("prod-web-01"), "{rendered}");
        assert!(rendered.contains("10.20.30.40"), "{rendered}");
        assert!(rendered.contains("2222"), "{rendered}");
        assert!(rendered.contains("ssh"), "{rendered}");
        assert!(rendered.contains("Production/Web"), "{rendered}");
        // Must never include user, identity path, or secret terms.
        for forbidden in [
            "root-admin",
            "id_secret_prod",
            "password",
            "passphrase",
            "private_key",
            "token",
        ] {
            assert!(
                !rendered.to_ascii_lowercase().contains(forbidden),
                "unexpected {forbidden} in {rendered}"
            );
        }
    }

    #[test]
    fn explicit_chips_can_be_added_removed_and_rendered() {
        let mut notes = NoteBook::new();
        let note_id = notes
            .create(
                "Nginx 502 Checklist",
                vec!["nginx".to_owned(), "prod".to_owned()],
                NoteScope::Global,
                "Check `systemctl status nginx`.",
                1_700_000_000,
            )
            .expect("note");
        let note = notes.get(note_id).expect("exists");

        let mut ctx = ExplicitContext::new()
            .with_chip(ContextChip::SelectedTerminalText {
                label: Some("prod-web-01".to_owned()),
                text: "upstream timed out (110: Connection timed out)".to_owned(),
                unredacted: false,
            })
            .with_chip(ContextChip::CommandBlock(CommandBlockContext {
                command: "ss -tlnp".to_owned(),
                output: "LISTEN 0 128 127.0.0.1:8080".to_owned(),
                exit_code: Some(0),
                cwd: Some("/etc/nginx".to_owned()),
                unredacted: false,
            }))
            .with_chip(ContextChip::Note(NoteContext::from_note(note)));

        assert_eq!(ctx.len(), 3);
        let assembled = assemble_user_prompt("Why is 502 happening?", &ctx, true);
        assert!(assembled.contains("upstream timed out"), "{assembled}");
        assert!(assembled.contains("ss -tlnp"), "{assembled}");
        assert!(assembled.contains("Nginx 502 Checklist"), "{assembled}");
        assert!(assembled.contains("Why is 502 happening?"), "{assembled}");

        // Removing the selection chip removes it from future prompts.
        ctx.remove(0).expect("removed");
        let assembled_after = assemble_user_prompt("Why is 502 happening?", &ctx, true);
        assert!(
            !assembled_after.contains("upstream timed out"),
            "{assembled_after}"
        );
        assert!(assembled_after.contains("ss -tlnp"), "{assembled_after}");
    }

    #[test]
    fn file_chip_rejects_binary_payloads_and_invalid_paths() {
        assert_eq!(
            FileContext::from_bytes("", FileContextSource::Local, None, b"hello"),
            Err(FileContextError::InvalidPath)
        );
        assert_eq!(
            FileContext::from_bytes("/etc/a\0b", FileContextSource::Sftp, None, b"hello"),
            Err(FileContextError::InvalidPath)
        );

        let png_bytes = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00];
        assert_eq!(
            FileContext::from_bytes("/tmp/pic.png", FileContextSource::Sftp, None, &png_bytes),
            Err(FileContextError::BinaryFile {
                path: "/tmp/pic.png".to_owned()
            })
        );

        let invalid_utf8 = [0xff, 0xfe, 0xfd];
        assert_eq!(
            FileContext::from_bytes(
                "/tmp/blob.bin",
                FileContextSource::Local,
                None,
                &invalid_utf8
            ),
            Err(FileContextError::BinaryFile {
                path: "/tmp/blob.bin".to_owned()
            })
        );

        assert_eq!(
            FileContext::from_text(
                "/tmp/nul.txt",
                FileContextSource::Local,
                None,
                "abc\0def",
                None,
                false
            ),
            Err(FileContextError::BinaryFile {
                path: "/tmp/nul.txt".to_owned()
            })
        );
    }

    #[test]
    fn file_chip_caps_oversized_utf8_text_with_explicit_truncation_notice() {
        let oversized: String = "汉".repeat(MAX_CONTEXT_CHIP_CHARS + 250);
        let file = FileContext::from_bytes(
            "/var/log/app.log",
            FileContextSource::Sftp,
            Some("prod-api".to_owned()),
            oversized.as_bytes(),
        )
        .expect("valid UTF-8 file");

        assert!(file.truncated);
        assert_eq!(file.content.chars().count(), MAX_CONTEXT_CHIP_CHARS);
        assert_eq!(file.total_bytes, Some(oversized.len() as u64));

        let chip = ContextChip::File(file);
        assert_eq!(chip.summary_label(), "File: app.log");
        let rendered = assemble_user_prompt(
            "Summarize errors",
            &ExplicitContext::new().with_chip(chip),
            true,
        );
        assert!(rendered.contains("### Attached File: /var/log/app.log (sftp, prod-api)"));
        assert!(rendered.contains("Truncated: yes"), "{rendered}");
        assert!(rendered.contains("...[truncated]"), "{rendered}");
        assert!(rendered.contains("Summarize errors"), "{rendered}");
    }

    #[test]
    fn file_monitor_and_snippet_chips_redact_by_default_and_toggle_via_unredacted() {
        let file = FileContext::from_text(
            "/etc/app/.env",
            FileContextSource::Sftp,
            Some("prod-web-01".to_owned()),
            &format!("OPENAI_API_KEY={SK_KEY}\nDATABASE_URL=postgres://ops:s3cret@db/app"),
            None,
            false,
        )
        .expect("file");

        let monitor = MonitorContext {
            session_label: "prod-web-01".to_owned(),
            scope: MonitorContextKind::Processes,
            focus: Some(format!("worker --api-key {SK_KEY}")),
            captured_at_ms: Some(1_700_000_000_000),
            summary: format!("PID 412 cpu=88.5% cmd=python worker.py --token {SK_KEY}\n{PEM}"),
            unredacted: false,
        };

        let mut snippets = shellune_core::SnippetBook::new();
        let snip_id = snippets
            .create("Restart Nginx", "sudo systemctl reload nginx")
            .expect("snippet");
        snippets
            .set_labels(
                snip_id,
                ["nginx", "ops"],
                Some(shellune_core::GroupPath::parse("Prod/Web").expect("folder")),
            )
            .expect("labels");
        let snippet_ctx = SnippetContext::from_snippet(snippets.get(snip_id).expect("snippet"));

        let mut ctx = ExplicitContext::new()
            .with_chip(ContextChip::File(file))
            .with_chip(ContextChip::Monitor(monitor))
            .with_chip(ContextChip::Snippet(snippet_ctx));

        assert_eq!(ctx.chips()[0].summary_label(), "File: .env");
        assert!(
            ctx.chips()[1]
                .summary_label()
                .starts_with("Monitor (prod-web-01):")
        );
        assert_eq!(ctx.chips()[2].summary_label(), "Snippet: Restart Nginx");
        assert!(ctx.chips()[0].is_redactable());
        assert!(ctx.chips()[1].is_redactable());
        assert!(!ctx.chips()[2].is_redactable());
        assert!(!ctx.chips()[0].is_terminal_text());
        assert!(!ctx.chips()[1].is_terminal_text());

        let redacted = assemble_user_prompt("Inspect host", &ctx, true);
        assert!(!redacted.contains(SK_KEY), "{redacted}");
        assert!(!redacted.contains("s3cret"), "{redacted}");
        assert!(!redacted.contains(PEM_BODY), "{redacted}");
        assert!(redacted.contains(REDACTED_PLACEHOLDER), "{redacted}");
        assert!(redacted.contains("### Attached File: /etc/app/.env (sftp, prod-web-01)"));
        assert!(redacted.contains("### System Monitor Snapshot (Processes - prod-web-01)"));
        assert!(redacted.contains("### Saved Snippet: Restart Nginx"));
        assert!(redacted.contains("sudo systemctl reload nginx"));
        assert!(
            ctx.redaction_count(true) >= 4,
            "{}",
            ctx.redaction_count(true)
        );
        assert_eq!(ctx.chips()[2].redaction_count(), 0);

        // Lifting redaction on File only reveals File's secrets while Monitor stays scrubbed.
        assert!(ctx.set_unredacted(0, true));
        assert!(!ctx.set_unredacted(2, true), "snippets are never redacted");
        let partial = assemble_user_prompt("Inspect host", &ctx, true);
        assert!(partial.contains("s3cret"), "{partial}");
        assert!(!partial.contains(PEM_BODY), "{partial}");

        // Lifting Monitor too reveals Monitor's secrets.
        assert!(ctx.set_unredacted(1, true));
        let lifted = assemble_user_prompt("Inspect host", &ctx, true);
        assert!(lifted.contains(PEM_BODY), "{lifted}");
        assert_eq!(ctx.redaction_count(true), 0);

        // JSON serialization round-trips cleanly.
        let encoded = serde_json::to_string(&ctx).expect("serialize");
        let decoded: ExplicitContext = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, ctx);
    }
}
