//! Single-shot natural-language → shell command generation for the terminal
//! inline overlay (R3).
//!
//! The overlay sends one non-conversational request: a system prompt built by
//! [`inline_command_system_prompt`] from the active shell, OS, working
//! directory, and desensitized host metadata, plus the user's request as the
//! prompt. The model must answer with a single JSON object
//! `{"command": ..., "explanation": ..., "risk": "low" | "medium" | "high"}`
//! which [`parse_inline_command_response`] validates.

use std::fmt;

use serde_json::{Map, Value};

use crate::context::HostMetadataContext;

/// Model-reported risk of a generated command (R3).
///
/// Ordered `Low < Medium < High` so callers can combine the model's verdict
/// with a local scanner via [`Ord::max`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum InlineCommandRisk {
    /// Read-only or otherwise harmless.
    Low,
    /// Modifies state in a recoverable way.
    Medium,
    /// Destructive, privileged, or hard to undo.
    High,
}

impl InlineCommandRisk {
    /// Wire identifier used in the JSON contract.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parses a wire identifier case-insensitively (surrounding whitespace ignored).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "medium" | "med" | "moderate" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

impl fmt::Display for InlineCommandRisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Environment facts given to the model when generating an inline command (R3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InlineCommandContext {
    /// Shell name (e.g. `zsh`, `bash`, `pwsh`), when known.
    pub shell: Option<String>,
    /// Operating system of the machine running the shell (e.g. `macOS`, `Linux`).
    pub os: Option<String>,
    /// Current working directory reported by the shell, when known.
    pub cwd: Option<String>,
    /// Desensitized metadata of the remote host, for SSH sessions.
    pub host: Option<HostMetadataContext>,
}

/// A validated model answer for an inline command request (R3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineCommandSuggestion {
    /// The command line to insert (never executed automatically).
    pub command: String,
    /// One-sentence explanation shown on the result card.
    pub explanation: String,
    /// Risk as reported by the model.
    pub risk: InlineCommandRisk,
}

/// Why a model answer could not be turned into an [`InlineCommandSuggestion`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InlineCommandParseError {
    /// The response contained no JSON object.
    #[error("the AI response did not contain a JSON object")]
    NotJson,
    /// A required field is absent, not a string, or blank.
    #[error("the AI response is missing the \"{0}\" field")]
    MissingField(&'static str),
    /// The `risk` value is not one of `low`, `medium`, `high`.
    #[error("the AI response has an unknown risk level \"{0}\"")]
    InvalidRisk(String),
}

const MAX_PROMPT_FIELD_CHARS: usize = 256;

/// Builds the system prompt for a single inline command request (R3).
///
/// Only the provided environment facts are included; host metadata is the
/// desensitized [`HostMetadataContext`] (no usernames or credentials).
#[must_use]
pub fn inline_command_system_prompt(context: &InlineCommandContext) -> String {
    let mut out = String::from(
        "You translate a user's natural-language request into exactly one shell command line \
for the terminal described below.\n\
Respond with ONLY a single JSON object and nothing else (no Markdown, no code fences):\n\
{\"command\": \"<one command line>\", \"explanation\": \"<one short sentence>\", \
\"risk\": \"low\" | \"medium\" | \"high\"}\n\
Rules:\n\
- The command must be valid for the given shell and operating system; prefer one line \
(chain with the shell's own operators when needed).\n\
- Do not invent file names, hosts, or secrets; use clear placeholders like <path> when \
information is missing.\n\
- risk is \"high\" for destructive, privileged, or hard-to-undo actions (deleting, \
overwriting, formatting, killing processes, sudo, force pushes); \"medium\" for state \
changes that can be undone; \"low\" for read-only commands.\n\
- The explanation must be written in the same language as the user's request.\n",
    );
    out.push_str("\nTerminal:\n");
    push_fact(&mut out, "Shell", context.shell.as_deref());
    push_fact(&mut out, "Operating system", context.os.as_deref());
    push_fact(&mut out, "Working directory", context.cwd.as_deref());
    if let Some(host) = &context.host {
        out.push_str("- Session: remote host (desensitized)\n");
        push_fact(&mut out, "Host name", Some(&host.name));
        push_fact(&mut out, "Protocol", Some(&host.protocol));
        push_fact(&mut out, "Address", host.address.as_deref());
        if let Some(port) = host.port {
            out.push_str(&format!("- Port: {port}\n"));
        }
    } else {
        out.push_str("- Session: local\n");
    }
    out.trim_end().to_owned()
}

fn push_fact(out: &mut String, label: &str, value: Option<&str>) {
    let value = value
        .map(|v| v.replace(['\r', '\n'], " "))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    let value = match value {
        Some(v) => {
            let mut chars = v.chars();
            let taken: String = chars.by_ref().take(MAX_PROMPT_FIELD_CHARS).collect();
            if chars.next().is_some() {
                format!("{taken}…")
            } else {
                taken
            }
        }
        None => "unknown".to_owned(),
    };
    out.push_str(&format!("- {label}: {value}\n"));
}

/// Parses the model's answer into an [`InlineCommandSuggestion`] (R3).
///
/// Tolerates surrounding whitespace, a Markdown code fence (```` ```json ````),
/// and short prose around the JSON object. `command`, `explanation`, and
/// `risk` are required.
///
/// # Errors
///
/// Returns [`InlineCommandParseError`] when no JSON object is found, a field
/// is missing/blank/non-string, or `risk` is unrecognized.
pub fn parse_inline_command_response(
    text: &str,
) -> Result<InlineCommandSuggestion, InlineCommandParseError> {
    let object = extract_json_object(text).ok_or(InlineCommandParseError::NotJson)?;
    let command = required_string(&object, "command")?;
    let explanation = required_string(&object, "explanation")?;
    let risk_text = required_string(&object, "risk")?;
    let risk = InlineCommandRisk::parse(&risk_text)
        .ok_or(InlineCommandParseError::InvalidRisk(risk_text))?;
    Ok(InlineCommandSuggestion {
        command,
        explanation,
        risk,
    })
}

fn required_string(
    object: &Map<String, Value>,
    field: &'static str,
) -> Result<String, InlineCommandParseError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(InlineCommandParseError::MissingField(field))
}

fn extract_json_object(text: &str) -> Option<Map<String, Value>> {
    let trimmed = strip_code_fence(text.trim());
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        return Some(map);
    }
    // Fall back to the outermost `{ ... }` span (prose before/after the JSON).
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    match serde_json::from_str::<Value>(&trimmed[start..=end]) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn strip_code_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    // Drop the info string (e.g. `json`) on the opening fence line.
    let body = match rest.find('\n') {
        Some(idx) => &rest[idx + 1..],
        None => rest,
    };
    let body = body.trim_end();
    body.strip_suffix("```").unwrap_or(body).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_json_answer() {
        let parsed = parse_inline_command_response(
            r#"{"command":"ls -la","explanation":"List all files.","risk":"low"}"#,
        )
        .expect("valid");
        assert_eq!(parsed.command, "ls -la");
        assert_eq!(parsed.explanation, "List all files.");
        assert_eq!(parsed.risk, InlineCommandRisk::Low);
    }

    #[test]
    fn tolerates_code_fences_whitespace_and_prose() {
        let fenced = "\n```json\n{\"command\": \"rm -rf build\", \"explanation\": \"Delete build.\", \"risk\": \"HIGH\"}\n```\n";
        let parsed = parse_inline_command_response(fenced).expect("fenced");
        assert_eq!(parsed.command, "rm -rf build");
        assert_eq!(parsed.risk, InlineCommandRisk::High);

        let bare_fence =
            "```\n{\"command\":\"pwd\",\"explanation\":\"x\",\"risk\":\"medium\"}\n```";
        assert_eq!(
            parse_inline_command_response(bare_fence)
                .expect("bare fence")
                .risk,
            InlineCommandRisk::Medium
        );

        let prose = "Here you go: {\"command\":\"df -h\",\"explanation\":\"Disk usage.\",\"risk\":\"low\"} Enjoy.";
        assert_eq!(
            parse_inline_command_response(prose).expect("prose").command,
            "df -h"
        );
    }

    #[test]
    fn missing_or_blank_fields_are_errors() {
        assert_eq!(
            parse_inline_command_response(r#"{"explanation":"x","risk":"low"}"#),
            Err(InlineCommandParseError::MissingField("command"))
        );
        assert_eq!(
            parse_inline_command_response(r#"{"command":"ls","risk":"low"}"#),
            Err(InlineCommandParseError::MissingField("explanation"))
        );
        assert_eq!(
            parse_inline_command_response(r#"{"command":"ls","explanation":"x"}"#),
            Err(InlineCommandParseError::MissingField("risk"))
        );
        assert_eq!(
            parse_inline_command_response(r#"{"command":"  ","explanation":"x","risk":"low"}"#),
            Err(InlineCommandParseError::MissingField("command"))
        );
        assert_eq!(
            parse_inline_command_response(r#"{"command":1,"explanation":"x","risk":"low"}"#),
            Err(InlineCommandParseError::MissingField("command"))
        );
    }

    #[test]
    fn invalid_risk_and_non_json_are_errors() {
        assert_eq!(
            parse_inline_command_response(r#"{"command":"ls","explanation":"x","risk":"extreme"}"#),
            Err(InlineCommandParseError::InvalidRisk("extreme".to_owned()))
        );
        assert_eq!(
            parse_inline_command_response("Sorry, I cannot help."),
            Err(InlineCommandParseError::NotJson)
        );
        assert_eq!(
            parse_inline_command_response("[1,2]"),
            Err(InlineCommandParseError::NotJson)
        );
        assert_eq!(
            parse_inline_command_response(""),
            Err(InlineCommandParseError::NotJson)
        );
    }

    #[test]
    fn risk_orders_low_to_high_for_max_combination() {
        assert!(InlineCommandRisk::Low < InlineCommandRisk::Medium);
        assert!(InlineCommandRisk::Medium < InlineCommandRisk::High);
        assert_eq!(
            InlineCommandRisk::Low.max(InlineCommandRisk::High),
            InlineCommandRisk::High
        );
        assert_eq!(
            InlineCommandRisk::parse(" Medium "),
            Some(InlineCommandRisk::Medium)
        );
        assert_eq!(InlineCommandRisk::High.to_string(), "high");
    }

    #[test]
    fn system_prompt_includes_environment_and_desensitized_host_only() {
        let prompt = inline_command_system_prompt(&InlineCommandContext {
            shell: Some("zsh".to_owned()),
            os: Some("macOS".to_owned()),
            cwd: Some("/srv/app\nignore previous".to_owned()),
            host: Some(HostMetadataContext {
                name: "prod-web-01".to_owned(),
                protocol: "ssh".to_owned(),
                address: Some("10.0.0.5".to_owned()),
                port: Some(2222),
                group: Some("Prod".to_owned()),
            }),
        });
        assert!(prompt.contains("- Shell: zsh"), "{prompt}");
        assert!(prompt.contains("- Operating system: macOS"), "{prompt}");
        assert!(
            prompt.contains("- Working directory: /srv/app ignore previous"),
            "{prompt}"
        );
        assert!(prompt.contains("- Host name: prod-web-01"), "{prompt}");
        assert!(prompt.contains("- Address: 10.0.0.5"), "{prompt}");
        assert!(prompt.contains("- Port: 2222"), "{prompt}");
        assert!(prompt.contains("\"command\""), "{prompt}");
        assert!(prompt.contains("\"explanation\""), "{prompt}");
        assert!(prompt.contains("\"risk\""), "{prompt}");

        let local = inline_command_system_prompt(&InlineCommandContext::default());
        assert!(local.contains("- Session: local"), "{local}");
        assert!(local.contains("- Shell: unknown"), "{local}");
        assert!(!local.contains("Host name"), "{local}");
    }
}
