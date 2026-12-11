//! Explicit, user-curated context assembly for Built-in AI Assistant turns (R3, R6).
//!
//! Shellune never reads or uploads terminal scrollback automatically. A request
//! built with an empty [`ExplicitContext`] sends only the user's prompt (and
//! prior conversation turns), containing zero terminal scrollback, host
//! metadata, or secret fields.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shellune_core::{ConnectionRecord, HostConfig, Note};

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
        }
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
        }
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

/// One visible, removable context chip attached to an AI turn (R3, R6).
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
    },
    /// One explicitly attached OSC 133/633 command block.
    CommandBlock(CommandBlockContext),
    /// Desensitized metadata for the active host.
    HostMetadata(HostMetadataContext),
    /// An explicitly attached Runbook note.
    Note(NoteContext),
}

impl ContextChip {
    /// Short single-line summary suitable for rendering a removable chip pill.
    #[must_use]
    pub fn summary_label(&self) -> String {
        match self {
            Self::SelectedTerminalText { label, text } => {
                if let Some(label) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    return label.to_owned();
                }
                let lines = text.lines().count().max(1);
                format!("Selection ({lines} lines)")
            }
            Self::RecentTerminalOutput { label, lines, text } => {
                let count = (*lines).max(text.lines().count().max(1));
                if let Some(label) = label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{label} ({count} lines)")
                } else {
                    format!("Recent output ({count} lines)")
                }
            }
            Self::CommandBlock(block) => {
                let first = block.command.lines().next().unwrap_or("").trim();
                if first.is_empty() {
                    "Command block".to_owned()
                } else {
                    truncate_inline(first, 40)
                }
            }
            Self::HostMetadata(host) => format!("Host: {}", host.name),
            Self::Note(note) => format!("Note: {}", note.title),
        }
    }

    /// Formats this chip as a self-contained Markdown section for the LLM prompt.
    #[must_use]
    pub fn render_block(&self) -> String {
        match self {
            Self::SelectedTerminalText { label, text } => {
                let heading = match label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(label) => format!("### Selected Terminal Text ({label})"),
                    None => "### Selected Terminal Text".to_owned(),
                };
                let bounded = truncate_block(text, MAX_CONTEXT_CHIP_CHARS);
                format!("{heading}\n```text\n{bounded}\n```")
            }
            Self::RecentTerminalOutput { label, text, .. } => {
                let heading = match label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(label) => format!("### Recent Terminal Output ({label})"),
                    None => "### Recent Terminal Output".to_owned(),
                };
                let bounded = truncate_block(text, MAX_CONTEXT_CHIP_CHARS);
                format!("{heading}\n```text\n{bounded}\n```")
            }
            Self::CommandBlock(block) => {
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
                if !block.command.trim().is_empty() {
                    let cmd = truncate_block(&block.command, MAX_CONTEXT_CHIP_CHARS);
                    out.push_str("Command:\n```sh\n");
                    out.push_str(&cmd);
                    out.push_str("\n```\n");
                }
                if !block.output.is_empty() {
                    let output = truncate_block(&block.output, MAX_CONTEXT_CHIP_CHARS);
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
                out.push_str(&body);
                out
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

    /// Renders all attached chips into a single Markdown section, or returns
    /// `None` when no chips are attached.
    #[must_use]
    pub fn render_for_prompt(&self) -> Option<String> {
        if self.chips.is_empty() {
            return None;
        }
        let mut sections = Vec::with_capacity(self.chips.len());
        for chip in &self.chips {
            sections.push(chip.render_block());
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
/// terminal scrollback or metadata.
#[must_use]
pub fn assemble_user_prompt(prompt: &str, context: &ExplicitContext) -> String {
    let trimmed = prompt.trim();
    match context.render_for_prompt() {
        None => trimmed.to_owned(),
        Some(rendered) if trimmed.is_empty() => rendered,
        Some(rendered) => format!("{rendered}\n\nUser request:\n{trimmed}"),
    }
}

fn truncate_inline(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

fn truncate_block(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}\n...[truncated]")
    } else {
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::{HostConfig, NoteBook, NoteScope};

    #[test]
    fn empty_context_returns_verbatim_prompt_with_no_extra_sections() {
        let context = ExplicitContext::new();
        assert!(context.is_empty());
        assert_eq!(context.render_for_prompt(), None);
        assert_eq!(
            assemble_user_prompt("  How do I inspect listening ports?  ", &context),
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
            })
            .with_chip(ContextChip::CommandBlock(CommandBlockContext {
                command: "ss -tlnp".to_owned(),
                output: "LISTEN 0 128 127.0.0.1:8080".to_owned(),
                exit_code: Some(0),
                cwd: Some("/etc/nginx".to_owned()),
            }))
            .with_chip(ContextChip::Note(NoteContext::from_note(note)));

        assert_eq!(ctx.len(), 3);
        let assembled = assemble_user_prompt("Why is 502 happening?", &ctx);
        assert!(assembled.contains("upstream timed out"), "{assembled}");
        assert!(assembled.contains("ss -tlnp"), "{assembled}");
        assert!(assembled.contains("Nginx 502 Checklist"), "{assembled}");
        assert!(assembled.contains("Why is 502 happening?"), "{assembled}");

        // Removing the selection chip removes it from future prompts.
        ctx.remove(0).expect("removed");
        let assembled_after = assemble_user_prompt("Why is 502 happening?", &ctx);
        assert!(
            !assembled_after.contains("upstream timed out"),
            "{assembled_after}"
        );
        assert!(assembled_after.contains("ss -tlnp"), "{assembled_after}");
    }
}
