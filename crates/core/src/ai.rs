//! Non-secret AI model provider metadata (R5, R9).
//!
//! Provider configurations hold only non-sensitive fields (name, protocol, base
//! URL, model identifier, plaintext-HTTP risk confirmation, and a boolean
//! `has_api_key` indicator). Actual API keys live exclusively in the encrypted
//! `VaultStore` under [`AiProviderId`] and never appear in `ai_providers.json`
//! or in any field matching storage's `SECRET_KEYS`.

use std::collections::HashSet;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ids::{AiProviderId, HostId};

/// The format version this build writes for `ai_providers.json`.
pub const AI_PROVIDERS_FORMAT_VERSION: u32 = 1;

/// Maximum length of a provider display name, in characters.
pub const MAX_AI_PROVIDER_NAME_CHARS: usize = 64;

/// Maximum length of a provider base URL, in characters.
pub const MAX_AI_BASE_URL_CHARS: usize = 512;

/// Maximum length of a model identifier, in characters.
pub const MAX_AI_MODEL_CHARS: usize = 128;

/// Maximum number of selectable models configured on one provider.
pub const MAX_AI_MODELS_PER_PROVIDER: usize = 10_000;

/// Minimum allowed sampling temperature for a provider.
pub const MIN_AI_TEMPERATURE: f32 = 0.0;

/// Maximum allowed sampling temperature for a provider.
pub const MAX_AI_TEMPERATURE: f32 = 2.0;

/// Maximum allowed output budget (`max_output_limit`) for a provider.
pub const MAX_AI_OUTPUT_LIMIT: u32 = 1_000_000;

/// Default estimated context window size (in tokens) when a model family is unknown.
pub const DEFAULT_AI_CONTEXT_WINDOW_TOKENS: u64 = 128_000;

/// Maximum allowed explicit context window size (`context_window_tokens`) for a provider.
pub const MAX_AI_CONTEXT_WINDOW_TOKENS: u64 = 10_000_000;

/// Maximum length of a global or per-host system prompt, in characters.
pub const MAX_AI_SYSTEM_PROMPT_CHARS: usize = 8_000;

/// Maximum number of per-host system prompt rules in a provider book.
pub const MAX_AI_HOST_RULES: usize = 256;

/// Maximum number of custom slash command templates in a provider book.
pub const MAX_AI_SLASH_TEMPLATES: usize = 128;

/// Maximum length of a custom slash command identifier (without leading `/`), in characters.
pub const MAX_AI_SLASH_COMMAND_CHARS: usize = 64;

/// Maximum length of a custom slash template title, in characters.
pub const MAX_AI_SLASH_TITLE_CHARS: usize = 120;

/// Maximum length of a custom slash template prompt body, in characters.
pub const MAX_AI_SLASH_PROMPT_CHARS: usize = 8_000;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Requested reasoning depth for models supporting configurable reasoning effort (R2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiReasoningEffort {
    /// Lower latency / lighter reasoning budget.
    Low,
    /// Balanced reasoning budget.
    Medium,
    /// Deeper multi-step reasoning budget.
    High,
}

impl AiReasoningEffort {
    /// Stable wire/config identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Host-specific operational system rule synced inside `ai_providers.json` (R2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHostRule {
    /// Bound host identifier.
    pub host_id: HostId,
    /// Additional operational instructions applied when chatting about this host.
    pub prompt: String,
}

/// User-defined slash command prompt template synced inside `ai_providers.json` (R2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiSlashTemplate {
    /// Stable unique identifier used for three-way sync merge.
    pub id: String,
    /// Command name without leading `/` (e.g. `"triage"`, `"nginx-check"`).
    pub command: String,
    /// Human-readable short title shown in the slash command picker.
    pub title: String,
    /// Prompt text inserted/expanded when this slash command is invoked.
    pub prompt: String,
}

/// Supported LLM wire protocols (R5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AiProtocol {
    /// OpenAI Chat Completions compatible API (OpenAI, DeepSeek, Ollama, vLLM, gateways).
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    /// OpenAI Responses API.
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    /// Anthropic Messages API.
    #[serde(rename = "anthropic")]
    Anthropic,
}

impl AiProtocol {
    /// Stable identifier string for serialization and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::OpenAiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
        }
    }
}

/// Why an AI provider configuration cannot be created, updated or loaded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AiProviderProblem {
    /// The display name is empty or whitespace.
    #[error("an AI provider needs a name")]
    EmptyName,
    /// The display name exceeds [`MAX_AI_PROVIDER_NAME_CHARS`].
    #[error("the AI provider name is longer than {max} characters")]
    NameTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The display name contains a control character.
    #[error("the AI provider name contains a control character")]
    ControlCharacterInName,
    /// The base URL is empty or whitespace.
    #[error("an AI provider needs a base URL")]
    EmptyBaseUrl,
    /// The base URL exceeds [`MAX_AI_BASE_URL_CHARS`].
    #[error("the AI provider base URL is longer than {max} characters")]
    BaseUrlTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The base URL is not a valid `http://` or `https://` URL without userinfo/query/fragment.
    #[error(
        "the AI provider base URL must be a valid http:// or https:// URL without embedded credentials, query or fragment"
    )]
    InvalidBaseUrl,
    /// Plaintext `http://` to a non-loopback host was not explicitly confirmed (R5).
    #[error(
        "plain http:// to non-loopback host \"{host}\" requires explicit insecure-HTTP confirmation"
    )]
    InsecureHttpNotConfirmed {
        /// The non-loopback host extracted from the URL.
        host: String,
    },
    /// The model identifier is empty or whitespace.
    #[error("an AI provider needs a model identifier")]
    EmptyModel,
    /// The model identifier exceeds [`MAX_AI_MODEL_CHARS`].
    #[error("the AI model identifier is longer than {max} characters")]
    ModelTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// The model identifier contains a control character.
    #[error("the AI model identifier contains a control character")]
    ControlCharacterInModel,
    /// The referenced provider does not exist in the book.
    #[error("the AI provider {id} is not configured")]
    Unknown {
        /// The missing identifier.
        id: AiProviderId,
    },
}

/// Why an AI provider's extended options, system rules, or custom slash templates
/// cannot be created or updated (R2).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AiBookProblem {
    /// One of the provider's model entries is invalid.
    #[error("{0}")]
    InvalidModel(#[from] AiProviderProblem),
    /// Too many models are configured on one provider.
    #[error("an AI provider can list at most {max} models")]
    TooManyModels {
        /// The limit that applies.
        max: usize,
    },
    /// Sampling temperature is NaN, infinite, or outside `0.0..=2.0`.
    #[error("the AI temperature must be between 0.0 and 2.0")]
    InvalidTemperature,
    /// Output limit is zero or exceeds [`MAX_AI_OUTPUT_LIMIT`].
    #[error("the AI output limit must be between 1 and {max}")]
    InvalidOutputLimit {
        /// The limit that applies.
        max: u32,
    },
    /// System prompt exceeds [`MAX_AI_SYSTEM_PROMPT_CHARS`].
    #[error("the AI system prompt is longer than {max} characters")]
    SystemPromptTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A host-specific system rule has an empty prompt.
    #[error("a host AI rule needs a non-empty prompt")]
    EmptyHostRulePrompt,
    /// Too many per-host rules are configured.
    #[error("at most {max} host AI rules can be configured")]
    TooManyHostRules {
        /// The limit that applies.
        max: usize,
    },
    /// A custom slash command name is empty.
    #[error("a slash template needs a command name")]
    EmptySlashCommand,
    /// A custom slash command name exceeds [`MAX_AI_SLASH_COMMAND_CHARS`].
    #[error("the slash command name is longer than {max} characters")]
    SlashCommandTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A custom slash command contains unsupported characters.
    #[error("the slash command name may only contain letters, digits, '-' and '_'")]
    InvalidSlashCommand,
    /// Two slash templates use the same command name.
    #[error("two slash templates share the command \"/{command}\"")]
    DuplicateSlashCommand {
        /// The colliding normalized command name.
        command: String,
    },
    /// A custom slash template title is empty.
    #[error("a slash template needs a title")]
    EmptySlashTitle,
    /// A custom slash template title exceeds [`MAX_AI_SLASH_TITLE_CHARS`].
    #[error("the slash template title is longer than {max} characters")]
    SlashTitleTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// A custom slash template title contains a control character.
    #[error("the slash template title contains a control character")]
    ControlCharacterInSlashTitle,
    /// A custom slash template prompt is empty.
    #[error("a slash template needs a prompt")]
    EmptySlashPrompt,
    /// A custom slash template prompt exceeds [`MAX_AI_SLASH_PROMPT_CHARS`].
    #[error("the slash template prompt is longer than {max} characters")]
    SlashPromptTooLong {
        /// The limit that applies.
        max: usize,
    },
    /// Too many slash templates are configured.
    #[error("at most {max} slash templates can be configured")]
    TooManySlashTemplates {
        /// The limit that applies.
        max: usize,
    },
    /// The referenced slash template does not exist in the book.
    #[error("the slash template \"{id}\" does not exist")]
    UnknownSlashTemplate {
        /// The missing template identifier.
        id: String,
    },
    /// The referenced provider does not exist in the book.
    #[error("the AI provider {id} is not configured")]
    UnknownProvider {
        /// The missing identifier.
        id: AiProviderId,
    },
}

/// Whether `host` names the local loopback interface (`localhost`, `127.0.0.0/8`,
/// `::1`, or an IPv4-mapped IPv6 loopback address).
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Parses and validates an AI provider base URL, returning `(is_http, host)`.
fn parse_base_url(url: &str) -> Result<(bool, String), AiProviderProblem> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(AiProviderProblem::EmptyBaseUrl);
    }
    if trimmed.chars().count() > MAX_AI_BASE_URL_CHARS {
        return Err(AiProviderProblem::BaseUrlTooLong {
            max: MAX_AI_BASE_URL_CHARS,
        });
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AiProviderProblem::InvalidBaseUrl);
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(AiProviderProblem::InvalidBaseUrl);
    }
    let (is_http, rest) = if let Some(rest) = strip_scheme_ignore_case(trimmed, "https://") {
        (false, rest)
    } else if let Some(rest) = strip_scheme_ignore_case(trimmed, "http://") {
        (true, rest)
    } else {
        return Err(AiProviderProblem::InvalidBaseUrl);
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(AiProviderProblem::InvalidBaseUrl);
    }
    let (host, port_part) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ip_part, after)) = bracketed.split_once(']') else {
            return Err(AiProviderProblem::InvalidBaseUrl);
        };
        if ip_part.is_empty() || ip_part.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(AiProviderProblem::InvalidBaseUrl);
        }
        let port = if after.is_empty() {
            None
        } else if let Some(port) = after.strip_prefix(':') {
            Some(port)
        } else {
            return Err(AiProviderProblem::InvalidBaseUrl);
        };
        (ip_part, port)
    } else if let Some((host_part, port)) = authority.rsplit_once(':') {
        // Bare IPv6 without brackets has multiple colons; reject it.
        if host_part.contains(':') {
            return Err(AiProviderProblem::InvalidBaseUrl);
        }
        (host_part, Some(port))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err(AiProviderProblem::InvalidBaseUrl);
    }
    if let Some(port) = port_part
        && (port.is_empty() || port.parse::<u16>().is_err())
    {
        return Err(AiProviderProblem::InvalidBaseUrl);
    }
    Ok((is_http, host.to_owned()))
}

fn strip_scheme_ignore_case<'a>(input: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix = input.get(..scheme.len())?;
    prefix
        .eq_ignore_ascii_case(scheme)
        .then(|| &input[scheme.len()..])
}

/// Returns the non-loopback host name if `url` uses plaintext `http://` and
/// requires explicit risk confirmation (R5).
#[must_use]
pub fn ai_requires_insecure_http_confirmation(url: &str) -> Option<String> {
    let Ok((is_http, host)) = parse_base_url(url) else {
        return None;
    };
    (is_http && !is_loopback_host(&host)).then_some(host)
}

/// Checks a provider display name.
///
/// # Errors
///
/// Returns [`AiProviderProblem`] on blank, control characters, or excessive length.
pub fn check_provider_name(name: &str) -> Result<(), AiProviderProblem> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AiProviderProblem::EmptyName);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AiProviderProblem::ControlCharacterInName);
    }
    if trimmed.chars().count() > MAX_AI_PROVIDER_NAME_CHARS {
        return Err(AiProviderProblem::NameTooLong {
            max: MAX_AI_PROVIDER_NAME_CHARS,
        });
    }
    Ok(())
}

/// Checks a provider base URL and enforces the non-loopback `http://` guard (R5).
///
/// # Errors
///
/// Returns [`AiProviderProblem`] if the URL is invalid or uses unconfirmed
/// non-loopback plaintext `http://`.
pub fn check_base_url(url: &str, allow_insecure_http: bool) -> Result<(), AiProviderProblem> {
    let (is_http, host) = parse_base_url(url)?;
    if is_http && !allow_insecure_http && !is_loopback_host(&host) {
        return Err(AiProviderProblem::InsecureHttpNotConfirmed { host });
    }
    Ok(())
}

/// Checks a model identifier.
///
/// # Errors
///
/// Returns [`AiProviderProblem`] on blank, control characters, or excessive length.
pub fn check_model(model: &str) -> Result<(), AiProviderProblem> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(AiProviderProblem::EmptyModel);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AiProviderProblem::ControlCharacterInModel);
    }
    if trimmed.chars().count() > MAX_AI_MODEL_CHARS {
        return Err(AiProviderProblem::ModelTooLong {
            max: MAX_AI_MODEL_CHARS,
        });
    }
    Ok(())
}

/// Checks an optional sampling temperature (`0.0..=2.0`, finite).
///
/// # Errors
///
/// Returns [`AiBookProblem::InvalidTemperature`] when out of range or non-finite.
pub fn check_temperature(temperature: f32) -> Result<(), AiBookProblem> {
    if !temperature.is_finite() || !(MIN_AI_TEMPERATURE..=MAX_AI_TEMPERATURE).contains(&temperature)
    {
        return Err(AiBookProblem::InvalidTemperature);
    }
    Ok(())
}

/// Checks an optional output limit (`1..=MAX_AI_OUTPUT_LIMIT`).
///
/// # Errors
///
/// Returns [`AiBookProblem::InvalidOutputLimit`] when zero or above [`MAX_AI_OUTPUT_LIMIT`].
pub fn check_output_limit(limit: u32) -> Result<(), AiBookProblem> {
    if limit == 0 || limit > MAX_AI_OUTPUT_LIMIT {
        return Err(AiBookProblem::InvalidOutputLimit {
            max: MAX_AI_OUTPUT_LIMIT,
        });
    }
    Ok(())
}

/// Why an AI provider's explicit `context_window_tokens` setting could not be updated.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AiContextWindowProblem {
    /// Context window size is zero or exceeds [`MAX_AI_CONTEXT_WINDOW_TOKENS`].
    #[error("the AI context window must be between 1 and {max} tokens")]
    OutOfRange {
        /// The upper bound that applies.
        max: u64,
    },
    /// The referenced provider does not exist in the book.
    #[error("the AI provider {id} is not configured")]
    UnknownProvider {
        /// The missing identifier.
        id: AiProviderId,
    },
}

/// Checks an optional context window capacity (`1..=MAX_AI_CONTEXT_WINDOW_TOKENS`).
///
/// # Errors
///
/// Returns [`AiContextWindowProblem::OutOfRange`] when zero or above
/// [`MAX_AI_CONTEXT_WINDOW_TOKENS`].
pub fn check_context_window_tokens(tokens: u64) -> Result<(), AiContextWindowProblem> {
    if tokens == 0 || tokens > MAX_AI_CONTEXT_WINDOW_TOKENS {
        return Err(AiContextWindowProblem::OutOfRange {
            max: MAX_AI_CONTEXT_WINDOW_TOKENS,
        });
    }
    Ok(())
}

/// Estimates a default context window capacity (in tokens) from a model identifier
/// and wire protocol when no explicit `context_window_tokens` override is configured.
#[must_use]
pub fn estimated_context_window_tokens(model: &str, protocol: AiProtocol) -> u64 {
    let trimmed = model.trim().to_ascii_lowercase();
    let base = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    if base.starts_with("claude-") {
        return 200_000;
    }
    if base.starts_with("gemini-1.5") || base.starts_with("gemini-2") {
        return 1_000_000;
    }
    if base.starts_with("gpt-4.1") {
        return 1_047_576;
    }
    if base.starts_with("gpt-5") {
        return 400_000;
    }
    if base.starts_with("o1") || base.starts_with("o3") || base.starts_with("o4") {
        return 200_000;
    }
    if base.starts_with("gpt-4o")
        || base.starts_with("gpt-4-turbo")
        || base.starts_with("gpt-4-0125")
        || base.starts_with("gpt-4-1106")
    {
        return 128_000;
    }
    if base == "gpt-4" || base.starts_with("gpt-4-0613") {
        return 8_192;
    }
    if base.starts_with("gpt-3.5") {
        return 16_385;
    }
    if base.starts_with("deepseek") || base.starts_with("qwen") {
        return 128_000;
    }
    if base.starts_with("llama-3.1")
        || base.starts_with("llama-3.2")
        || base.starts_with("llama-3.3")
        || base.starts_with("llama3.1")
        || base.starts_with("llama3.2")
        || base.starts_with("llama3.3")
    {
        return 128_000;
    }
    if base.starts_with("llama-3") || base.starts_with("llama3") {
        return 8_192;
    }
    match protocol {
        AiProtocol::Anthropic => 200_000,
        AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses => {
            DEFAULT_AI_CONTEXT_WINDOW_TOKENS
        }
    }
}

/// Checks a global or host-specific system prompt length.
///
/// # Errors
///
/// Returns [`AiBookProblem::SystemPromptTooLong`] if it exceeds [`MAX_AI_SYSTEM_PROMPT_CHARS`].
pub fn check_system_prompt(prompt: &str) -> Result<(), AiBookProblem> {
    if prompt.chars().count() > MAX_AI_SYSTEM_PROMPT_CHARS {
        return Err(AiBookProblem::SystemPromptTooLong {
            max: MAX_AI_SYSTEM_PROMPT_CHARS,
        });
    }
    Ok(())
}

/// Normalizes and validates a custom slash command name (stripping one optional leading `/`).
///
/// # Errors
///
/// Returns [`AiBookProblem`] on empty, overlong, or invalid command names.
pub fn normalize_slash_command(command: &str) -> Result<String, AiBookProblem> {
    let stripped = command.trim().strip_prefix('/').unwrap_or(command.trim());
    if stripped.is_empty() {
        return Err(AiBookProblem::EmptySlashCommand);
    }
    if stripped.chars().count() > MAX_AI_SLASH_COMMAND_CHARS {
        return Err(AiBookProblem::SlashCommandTooLong {
            max: MAX_AI_SLASH_COMMAND_CHARS,
        });
    }
    if !stripped
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AiBookProblem::InvalidSlashCommand);
    }
    Ok(stripped.to_ascii_lowercase())
}

fn check_slash_title(title: &str) -> Result<String, AiBookProblem> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(AiBookProblem::EmptySlashTitle);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AiBookProblem::ControlCharacterInSlashTitle);
    }
    if trimmed.chars().count() > MAX_AI_SLASH_TITLE_CHARS {
        return Err(AiBookProblem::SlashTitleTooLong {
            max: MAX_AI_SLASH_TITLE_CHARS,
        });
    }
    Ok(trimmed.to_owned())
}

fn check_slash_prompt(prompt: &str) -> Result<String, AiBookProblem> {
    if prompt.trim().is_empty() {
        return Err(AiBookProblem::EmptySlashPrompt);
    }
    if prompt.chars().count() > MAX_AI_SLASH_PROMPT_CHARS {
        return Err(AiBookProblem::SlashPromptTooLong {
            max: MAX_AI_SLASH_PROMPT_CHARS,
        });
    }
    Ok(prompt.to_owned())
}

fn normalize_models(
    models: impl IntoIterator<Item = String>,
) -> Result<Vec<String>, AiBookProblem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in models {
        check_model(&raw)?;
        let trimmed = raw.trim().to_owned();
        if seen.insert(trimmed.clone()) {
            out.push(trimmed);
            if out.len() > MAX_AI_MODELS_PER_PROVIDER {
                return Err(AiBookProblem::TooManyModels {
                    max: MAX_AI_MODELS_PER_PROVIDER,
                });
            }
        }
    }
    Ok(out)
}

/// Non-secret metadata for one configured AI model provider (R2, R5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiProviderConfig {
    id: AiProviderId,
    name: String,
    protocol: AiProtocol,
    base_url: String,
    model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_output_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_window_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<AiReasoningEffort>,
    #[serde(default, skip_serializing_if = "is_false")]
    allow_insecure_http: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    has_api_key: bool,
}

impl AiProviderConfig {
    /// Creates a new validated provider configuration with a fresh id.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem`] when any field is invalid or an unconfirmed
    /// non-loopback `http://` URL is supplied.
    pub fn new(
        name: impl Into<String>,
        protocol: AiProtocol,
        base_url: impl Into<String>,
        model: impl Into<String>,
        allow_insecure_http: bool,
        has_api_key: bool,
    ) -> Result<Self, AiProviderProblem> {
        let name = name.into();
        let base_url = base_url.into();
        let model = model.into();
        check_provider_name(&name)?;
        check_base_url(&base_url, allow_insecure_http)?;
        check_model(&model)?;
        Ok(Self {
            id: AiProviderId::new(),
            name: name.trim().to_owned(),
            protocol,
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            model: model.trim().to_owned(),
            models: Vec::new(),
            temperature: None,
            max_output_limit: None,
            context_window_tokens: None,
            reasoning_effort: None,
            allow_insecure_http,
            has_api_key,
        })
    }

    /// Stable provider identifier (also keys its encrypted API key in `VaultStore`).
    #[must_use]
    pub fn id(&self) -> AiProviderId {
        self.id
    }

    /// Display name shown in Settings and the AI panel selector.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Wire protocol (`OpenAiCompatible`, `OpenAiResponses`, or `Anthropic`).
    #[must_use]
    pub fn protocol(&self) -> AiProtocol {
        self.protocol
    }

    /// Normalized base URL (trimmed, without trailing slash).
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Default model identifier sent to the provider.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Additional selectable model identifiers configured on this provider.
    #[must_use]
    pub fn models(&self) -> &[String] {
        &self.models
    }

    /// All selectable models for this provider: the default [`Self::model`] first,
    /// followed by any distinct additional entries from [`Self::models`].
    #[must_use]
    pub fn all_models(&self) -> Vec<String> {
        let mut seen = HashSet::with_capacity(self.models.len() + 1);
        std::iter::once(&self.model)
            .chain(&self.models)
            .filter(|m| seen.insert(m.as_str()))
            .cloned()
            .collect()
    }

    /// Whether a conversation can still use its saved choice.
    #[must_use]
    pub fn has_model(&self, model: &str) -> bool {
        self.model == model || self.models.iter().any(|id| id == model)
    }

    /// Optional sampling temperature (`0.0..=2.0`).
    #[must_use]
    pub fn temperature(&self) -> Option<f32> {
        self.temperature
    }

    /// Optional output length cap (`1..=MAX_AI_OUTPUT_LIMIT`).
    #[must_use]
    pub fn max_output_limit(&self) -> Option<u32> {
        self.max_output_limit
    }

    /// Optional explicit context window capacity in tokens (`1..=MAX_AI_CONTEXT_WINDOW_TOKENS`).
    #[must_use]
    pub fn context_window_tokens(&self) -> Option<u64> {
        self.context_window_tokens
    }

    /// Effective context window capacity in tokens for `model` (or this provider's
    /// default model), falling back to [`estimated_context_window_tokens`] when unset.
    #[must_use]
    pub fn effective_context_window_tokens(&self, model: Option<&str>) -> u64 {
        self.context_window_tokens.unwrap_or_else(|| {
            estimated_context_window_tokens(model.unwrap_or(&self.model), self.protocol)
        })
    }

    /// Updates the optional context window capacity override (`1..=MAX_AI_CONTEXT_WINDOW_TOKENS`).
    ///
    /// # Errors
    ///
    /// Returns [`AiContextWindowProblem::OutOfRange`] when zero or above the maximum.
    pub fn set_context_window_tokens(
        &mut self,
        tokens: Option<u64>,
    ) -> Result<(), AiContextWindowProblem> {
        if let Some(tokens) = tokens {
            check_context_window_tokens(tokens)?;
        }
        self.context_window_tokens = tokens;
        Ok(())
    }

    /// Optional reasoning effort hint for reasoning-capable models.
    #[must_use]
    pub fn reasoning_effort(&self) -> Option<AiReasoningEffort> {
        self.reasoning_effort
    }

    /// Replaces the provider's selectable model list after trimming and deduplicating.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if any model is invalid or the list exceeds [`MAX_AI_MODELS_PER_PROVIDER`].
    pub fn set_models(
        &mut self,
        models: impl IntoIterator<Item = String>,
    ) -> Result<(), AiBookProblem> {
        self.models = normalize_models(models)?;
        Ok(())
    }

    /// Updates optional generation parameters (`temperature`, `max_output_limit`, `reasoning_effort`).
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if `temperature` or `max_output_limit` is out of range.
    pub fn set_generation_options(
        &mut self,
        temperature: Option<f32>,
        max_output_limit: Option<u32>,
        reasoning_effort: Option<AiReasoningEffort>,
    ) -> Result<(), AiBookProblem> {
        if let Some(temp) = temperature {
            check_temperature(temp)?;
        }
        if let Some(limit) = max_output_limit {
            check_output_limit(limit)?;
        }
        self.temperature = temperature;
        self.max_output_limit = max_output_limit;
        self.reasoning_effort = reasoning_effort;
        Ok(())
    }

    /// Whether the user explicitly confirmed plaintext `http://` to a non-loopback host.
    #[must_use]
    pub fn allow_insecure_http(&self) -> bool {
        self.allow_insecure_http
    }

    /// Pure boolean indicator that an API key is stored in `VaultStore`.
    #[must_use]
    pub fn has_api_key(&self) -> bool {
        self.has_api_key
    }

    /// Whether this provider uses plaintext `http://` over a non-loopback network.
    #[must_use]
    pub fn uses_insecure_remote_http(&self) -> bool {
        ai_requires_insecure_http_confirmation(&self.base_url).is_some()
    }

    /// Validates this provider's core endpoint and model fields strictly.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem`] if name, URL, or any model identifier is unusable.
    pub fn validate(&self) -> Result<(), AiProviderProblem> {
        check_provider_name(&self.name)?;
        check_base_url(&self.base_url, self.allow_insecure_http)?;
        check_model(&self.model)?;
        for model in &self.models {
            check_model(model)?;
        }
        Ok(())
    }

    /// Validates extended provider metadata (`models` count, `temperature`, `max_output_limit`).
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if any extended option is out of bounds.
    pub fn validate_options(&self) -> Result<(), AiBookProblem> {
        if self.models.len() > MAX_AI_MODELS_PER_PROVIDER {
            return Err(AiBookProblem::TooManyModels {
                max: MAX_AI_MODELS_PER_PROVIDER,
            });
        }
        if let Some(temp) = self.temperature {
            check_temperature(temp)?;
        }
        if let Some(limit) = self.max_output_limit {
            check_output_limit(limit)?;
        }
        Ok(())
    }
}

/// A versioned collection of non-secret AI provider configurations (`ai_providers.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiProviderBook {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_provider_id: Option<AiProviderId>,
    #[serde(default)]
    providers: Vec<AiProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    global_system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    host_system_prompts: Vec<AiHostRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    slash_templates: Vec<AiSlashTemplate>,
}

impl Default for AiProviderBook {
    fn default() -> Self {
        Self::new()
    }
}

impl AiProviderBook {
    /// An empty provider book at the current format version.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: AI_PROVIDERS_FORMAT_VERSION,
            default_provider_id: None,
            providers: Vec::new(),
            global_system_prompt: None,
            host_system_prompts: Vec::new(),
            slash_templates: Vec::new(),
        }
    }

    /// Format version.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Every configured provider, in stored order.
    #[must_use]
    pub fn providers(&self) -> &[AiProviderConfig] {
        &self.providers
    }

    /// Number of configured providers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// Whether no providers are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Looks up one provider by id.
    #[must_use]
    pub fn get(&self, id: AiProviderId) -> Option<&AiProviderConfig> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    /// The configured default provider id, if any.
    #[must_use]
    pub fn default_provider_id(&self) -> Option<AiProviderId> {
        self.default_provider_id
    }

    /// The active default provider, falling back to the first configured provider.
    #[must_use]
    pub fn default_provider(&self) -> Option<&AiProviderConfig> {
        self.default_provider_id
            .and_then(|id| self.get(id))
            .or_else(|| self.providers.first())
    }

    /// Adds a provider configuration and returns its id.
    ///
    /// If no default provider is currently set, the newly added provider becomes
    /// the default.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem`] if validation fails.
    pub fn create(
        &mut self,
        name: impl Into<String>,
        protocol: AiProtocol,
        base_url: impl Into<String>,
        model: impl Into<String>,
        allow_insecure_http: bool,
        has_api_key: bool,
    ) -> Result<AiProviderId, AiProviderProblem> {
        let provider = AiProviderConfig::new(
            name,
            protocol,
            base_url,
            model,
            allow_insecure_http,
            has_api_key,
        )?;
        let id = provider.id;
        self.providers.push(provider);
        if self.default_provider_id.is_none() {
            self.default_provider_id = Some(id);
        }
        Ok(id)
    }

    /// Replaces the fields of an existing provider, keeping its id.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem`] if validation fails or `id` is missing.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        id: AiProviderId,
        name: impl Into<String>,
        protocol: AiProtocol,
        base_url: impl Into<String>,
        model: impl Into<String>,
        allow_insecure_http: bool,
        has_api_key: bool,
    ) -> Result<(), AiProviderProblem> {
        let name = name.into();
        let base_url = base_url.into();
        let model = model.into();
        check_provider_name(&name)?;
        check_base_url(&base_url, allow_insecure_http)?;
        check_model(&model)?;
        let Some(provider) = self.providers.iter_mut().find(|provider| provider.id == id) else {
            return Err(AiProviderProblem::Unknown { id });
        };
        provider.name = name.trim().to_owned();
        provider.protocol = protocol;
        provider.base_url = base_url.trim().trim_end_matches('/').to_owned();
        provider.model = model.trim().to_owned();
        provider.allow_insecure_http = allow_insecure_http;
        provider.has_api_key = has_api_key;
        Ok(())
    }

    /// Updates only the `has_api_key` indicator of an existing provider.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem::Unknown`] when `id` is missing.
    pub fn set_has_api_key(
        &mut self,
        id: AiProviderId,
        has_api_key: bool,
    ) -> Result<(), AiProviderProblem> {
        let Some(provider) = self.providers.iter_mut().find(|provider| provider.id == id) else {
            return Err(AiProviderProblem::Unknown { id });
        };
        provider.has_api_key = has_api_key;
        Ok(())
    }

    /// Updates the selectable models list for an existing provider.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if `id` is missing or any model fails validation.
    pub fn set_provider_models(
        &mut self,
        id: AiProviderId,
        models: impl IntoIterator<Item = String>,
    ) -> Result<(), AiBookProblem> {
        let normalized = normalize_models(models)?;
        let Some(provider) = self.providers.iter_mut().find(|provider| provider.id == id) else {
            return Err(AiBookProblem::UnknownProvider { id });
        };
        provider.models = normalized;
        Ok(())
    }

    /// Updates generation options (`temperature`, `max_output_limit`, `reasoning_effort`)
    /// for an existing provider.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if `id` is missing or any option is invalid.
    pub fn set_provider_options(
        &mut self,
        id: AiProviderId,
        temperature: Option<f32>,
        max_output_limit: Option<u32>,
        reasoning_effort: Option<AiReasoningEffort>,
    ) -> Result<(), AiBookProblem> {
        if let Some(temp) = temperature {
            check_temperature(temp)?;
        }
        if let Some(limit) = max_output_limit {
            check_output_limit(limit)?;
        }
        let Some(provider) = self.providers.iter_mut().find(|provider| provider.id == id) else {
            return Err(AiBookProblem::UnknownProvider { id });
        };
        provider.temperature = temperature;
        provider.max_output_limit = max_output_limit;
        provider.reasoning_effort = reasoning_effort;
        Ok(())
    }

    /// Updates the optional context window size override (`context_window_tokens`)
    /// for an existing provider.
    ///
    /// # Errors
    ///
    /// Returns [`AiContextWindowProblem`] if `id` is missing or `context_window_tokens` is out of range.
    pub fn set_provider_context_window(
        &mut self,
        id: AiProviderId,
        context_window_tokens: Option<u64>,
    ) -> Result<(), AiContextWindowProblem> {
        if let Some(tokens) = context_window_tokens {
            check_context_window_tokens(tokens)?;
        }
        let Some(provider) = self.providers.iter_mut().find(|provider| provider.id == id) else {
            return Err(AiContextWindowProblem::UnknownProvider { id });
        };
        provider.context_window_tokens = context_window_tokens;
        Ok(())
    }

    /// Global operational system rule applied across AI conversations, if configured.
    #[must_use]
    pub fn global_system_prompt(&self) -> Option<&str> {
        self.global_system_prompt.as_deref()
    }

    /// Sets or clears the global operational system prompt (blank/whitespace clears it).
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem::SystemPromptTooLong`] if the text exceeds [`MAX_AI_SYSTEM_PROMPT_CHARS`].
    pub fn set_global_system_prompt(
        &mut self,
        prompt: Option<String>,
    ) -> Result<(), AiBookProblem> {
        match prompt {
            Some(text) if !text.trim().is_empty() => {
                check_system_prompt(&text)?;
                self.global_system_prompt = Some(text);
            }
            _ => {
                self.global_system_prompt = None;
            }
        }
        Ok(())
    }

    /// Every configured host-specific system rule.
    #[must_use]
    pub fn host_system_prompts(&self) -> &[AiHostRule] {
        &self.host_system_prompts
    }

    /// Looks up the host-specific system prompt for `host_id`, if any.
    #[must_use]
    pub fn host_system_prompt(&self, host_id: HostId) -> Option<&str> {
        self.host_system_prompts
            .iter()
            .find(|rule| rule.host_id == host_id)
            .map(|rule| rule.prompt.as_str())
    }

    /// Sets or updates the system rule for `host_id`; a blank prompt removes the rule.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if the prompt is too long or [`MAX_AI_HOST_RULES`] would be exceeded.
    pub fn set_host_system_prompt(
        &mut self,
        host_id: HostId,
        prompt: impl Into<String>,
    ) -> Result<(), AiBookProblem> {
        let prompt = prompt.into();
        if prompt.trim().is_empty() {
            self.remove_host_system_prompt(host_id);
            return Ok(());
        }
        check_system_prompt(&prompt)?;
        if let Some(existing) = self
            .host_system_prompts
            .iter_mut()
            .find(|rule| rule.host_id == host_id)
        {
            existing.prompt = prompt;
            return Ok(());
        }
        if self.host_system_prompts.len() >= MAX_AI_HOST_RULES {
            return Err(AiBookProblem::TooManyHostRules {
                max: MAX_AI_HOST_RULES,
            });
        }
        self.host_system_prompts
            .push(AiHostRule { host_id, prompt });
        Ok(())
    }

    /// Removes the host-specific system rule for `host_id`, returning it if present.
    pub fn remove_host_system_prompt(&mut self, host_id: HostId) -> Option<AiHostRule> {
        let index = self
            .host_system_prompts
            .iter()
            .position(|rule| rule.host_id == host_id)?;
        Some(self.host_system_prompts.remove(index))
    }

    /// Every configured custom slash command template.
    #[must_use]
    pub fn slash_templates(&self) -> &[AiSlashTemplate] {
        &self.slash_templates
    }

    /// Looks up a custom slash command template by id.
    #[must_use]
    pub fn get_slash_template(&self, id: &str) -> Option<&AiSlashTemplate> {
        self.slash_templates.iter().find(|tpl| tpl.id == id)
    }

    /// Creates a new custom slash command template and returns its stable id.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] on invalid fields, duplicate command name, or exceeding [`MAX_AI_SLASH_TEMPLATES`].
    pub fn create_slash_template(
        &mut self,
        command: impl Into<String>,
        title: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Result<String, AiBookProblem> {
        if self.slash_templates.len() >= MAX_AI_SLASH_TEMPLATES {
            return Err(AiBookProblem::TooManySlashTemplates {
                max: MAX_AI_SLASH_TEMPLATES,
            });
        }
        let command = normalize_slash_command(&command.into())?;
        let title = check_slash_title(&title.into())?;
        let prompt = check_slash_prompt(&prompt.into())?;
        if self.slash_templates.iter().any(|tpl| {
            normalize_slash_command(&tpl.command).ok().as_deref() == Some(command.as_str())
        }) {
            return Err(AiBookProblem::DuplicateSlashCommand { command });
        }
        let id = Uuid::new_v4().to_string();
        self.slash_templates.push(AiSlashTemplate {
            id: id.clone(),
            command,
            title,
            prompt,
        });
        Ok(id)
    }

    /// Updates an existing custom slash command template in place.
    ///
    /// # Errors
    ///
    /// Returns [`AiBookProblem`] if `id` is missing, any field is invalid, or the command collides.
    pub fn update_slash_template(
        &mut self,
        id: &str,
        command: impl Into<String>,
        title: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Result<(), AiBookProblem> {
        let command = normalize_slash_command(&command.into())?;
        let title = check_slash_title(&title.into())?;
        let prompt = check_slash_prompt(&prompt.into())?;
        if self.slash_templates.iter().any(|tpl| {
            tpl.id != id
                && normalize_slash_command(&tpl.command).ok().as_deref() == Some(command.as_str())
        }) {
            return Err(AiBookProblem::DuplicateSlashCommand { command });
        }
        let Some(existing) = self.slash_templates.iter_mut().find(|tpl| tpl.id == id) else {
            return Err(AiBookProblem::UnknownSlashTemplate { id: id.to_owned() });
        };
        existing.command = command;
        existing.title = title;
        existing.prompt = prompt;
        Ok(())
    }

    /// Removes a custom slash command template by id.
    pub fn remove_slash_template(&mut self, id: &str) -> Option<AiSlashTemplate> {
        let index = self.slash_templates.iter().position(|tpl| tpl.id == id)?;
        Some(self.slash_templates.remove(index))
    }

    /// Whether the book has no providers, no system rules, and no slash templates.
    #[must_use]
    pub fn is_completely_empty(&self) -> bool {
        self.providers.is_empty()
            && self.global_system_prompt.is_none()
            && self.host_system_prompts.is_empty()
            && self.slash_templates.is_empty()
    }

    /// Sets or clears the default provider.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem::Unknown`] when `Some(id)` does not match any provider.
    pub fn set_default(&mut self, id: Option<AiProviderId>) -> Result<(), AiProviderProblem> {
        if let Some(id) = id
            && self.get(id).is_none()
        {
            return Err(AiProviderProblem::Unknown { id });
        }
        self.default_provider_id = id;
        Ok(())
    }

    /// Removes one provider. If it was the default, the default falls back to
    /// the first remaining provider (or `None` when empty).
    pub fn remove(&mut self, id: AiProviderId) -> Option<AiProviderConfig> {
        let index = self
            .providers
            .iter()
            .position(|provider| provider.id == id)?;
        let removed = self.providers.remove(index);
        if self.default_provider_id == Some(id) {
            self.default_provider_id = self.providers.first().map(AiProviderConfig::id);
        }
        Some(removed)
    }

    /// Validates a deserialized provider book strictly.
    ///
    /// # Errors
    ///
    /// Returns the reason the document cannot be used: unsupported format version,
    /// duplicate provider id, invalid provider fields, or dangling default id.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != AI_PROVIDERS_FORMAT_VERSION {
            return Err(format!(
                "format version {} is not the version this build writes ({AI_PROVIDERS_FORMAT_VERSION}). The AI providers were not loaded and nothing was overwritten.",
                self.version
            ));
        }
        let mut seen = HashSet::new();
        for provider in &self.providers {
            provider.validate().map_err(|problem| {
                format!("the AI provider {} is not valid: {problem}", provider.id)
            })?;
            provider.validate_options().map_err(|problem| {
                format!("the AI provider {} is not valid: {problem}", provider.id)
            })?;
            if let Some(tokens) = provider.context_window_tokens {
                check_context_window_tokens(tokens).map_err(|problem| {
                    format!("the AI provider {} is not valid: {problem}", provider.id)
                })?;
            }
            if !seen.insert(provider.id) {
                return Err(format!(
                    "two AI providers share the id {}; the file was not loaded",
                    provider.id
                ));
            }
        }
        if let Some(default_id) = self.default_provider_id
            && !seen.contains(&default_id)
        {
            return Err(format!(
                "the default AI provider {default_id} does not exist in the provider list"
            ));
        }
        if let Some(global_prompt) = self.global_system_prompt.as_deref() {
            check_system_prompt(global_prompt).map_err(|problem| {
                format!("the global AI system prompt is not valid: {problem}")
            })?;
        }
        if self.host_system_prompts.len() > MAX_AI_HOST_RULES {
            return Err(format!(
                "the AI provider book has {} host rules, exceeding the {MAX_AI_HOST_RULES} limit",
                self.host_system_prompts.len()
            ));
        }
        let mut seen_hosts = HashSet::new();
        for rule in &self.host_system_prompts {
            if !seen_hosts.insert(rule.host_id) {
                return Err(format!(
                    "two AI host rules share the host id {}; the file was not loaded",
                    rule.host_id
                ));
            }
            if rule.prompt.trim().is_empty() {
                return Err(format!(
                    "the AI host rule for {} has an empty prompt",
                    rule.host_id
                ));
            }
            check_system_prompt(&rule.prompt).map_err(|problem| {
                format!(
                    "the AI host rule for {} is not valid: {problem}",
                    rule.host_id
                )
            })?;
        }
        if self.slash_templates.len() > MAX_AI_SLASH_TEMPLATES {
            return Err(format!(
                "the AI provider book has {} slash templates, exceeding the {MAX_AI_SLASH_TEMPLATES} limit",
                self.slash_templates.len()
            ));
        }
        let mut seen_tpl_ids = HashSet::new();
        let mut seen_commands = HashSet::new();
        for tpl in &self.slash_templates {
            let trimmed_id = tpl.id.trim();
            if trimmed_id.is_empty() || trimmed_id.chars().any(char::is_control) {
                return Err("a slash template has an invalid id".to_owned());
            }
            if !seen_tpl_ids.insert(trimmed_id) {
                return Err(format!(
                    "two slash templates share the id \"{}\"; the file was not loaded",
                    tpl.id
                ));
            }
            let normalized_cmd = normalize_slash_command(&tpl.command).map_err(|problem| {
                format!("the slash template {} is not valid: {problem}", tpl.id)
            })?;
            if !seen_commands.insert(normalized_cmd.clone()) {
                return Err(format!(
                    "two slash templates share the command \"/{normalized_cmd}\""
                ));
            }
            check_slash_title(&tpl.title).map_err(|problem| {
                format!("the slash template {} is not valid: {problem}", tpl.id)
            })?;
            check_slash_prompt(&tpl.prompt).map_err(|problem| {
                format!("the slash template {} is not valid: {problem}", tpl.id)
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_round_trip_and_contain_no_secret_keys() {
        let mut book = AiProviderBook::new();
        let openai = book
            .create(
                "  OpenAI Prod  ",
                AiProtocol::OpenAiCompatible,
                "https://api.openai.com/v1/",
                "gpt-4.1",
                false,
                true,
            )
            .expect("created");
        let responses = book
            .create(
                "OpenAI Responses",
                AiProtocol::OpenAiResponses,
                "https://api.openai.com/v1/responses",
                "gpt-4.1",
                false,
                false,
            )
            .expect("created");
        let anthropic = book
            .create(
                "Claude",
                AiProtocol::Anthropic,
                "https://api.anthropic.com",
                "claude-sonnet-4-20250514",
                false,
                true,
            )
            .expect("created");
        let ollama = book
            .create(
                "Local Ollama",
                AiProtocol::OpenAiCompatible,
                "http://127.0.0.1:11434/v1",
                "qwen2.5-coder",
                false,
                false,
            )
            .expect("loopback http allowed without confirmation");

        assert_eq!(book.default_provider_id(), Some(openai));
        assert_eq!(
            book.get(openai).expect("exists").base_url(),
            "https://api.openai.com/v1"
        );
        assert!(
            !book
                .get(ollama)
                .expect("exists")
                .uses_insecure_remote_http()
        );

        book.set_default(Some(anthropic)).expect("default changed");
        assert_eq!(book.default_provider_id(), Some(anthropic));

        let json = serde_json::to_string_pretty(&book).expect("encodes");
        assert!(json.contains("\"openai_compatible\""), "{json}");
        assert!(json.contains("\"openai_responses\""), "{json}");
        assert!(json.contains("\"anthropic\""), "{json}");
        assert_eq!(AiProtocol::OpenAiResponses.as_str(), "openai_responses");
        for forbidden in [
            "password",
            "passphrase",
            "secret",
            "token",
            "credential",
            "private_key",
        ] {
            assert!(!json.to_ascii_lowercase().contains(forbidden), "{json}");
        }
        let decoded: AiProviderBook = serde_json::from_str(&json).expect("decodes");
        assert_eq!(decoded, book);
        assert_eq!(decoded.validate(), Ok(()));
        assert_eq!(decoded.version(), AI_PROVIDERS_FORMAT_VERSION);
        assert_eq!(
            decoded
                .get(responses)
                .expect("responses provider")
                .protocol(),
            AiProtocol::OpenAiResponses
        );

        // Removing the default falls back to the first remaining provider.
        book.remove(anthropic).expect("removed");
        assert_eq!(book.default_provider_id(), Some(openai));
    }

    #[test]
    fn non_loopback_http_requires_explicit_confirmation() {
        let mut book = AiProviderBook::new();
        assert_eq!(
            book.create(
                "LAN Gateway",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.12:8080/v1",
                "llama3",
                false,
                false,
            ),
            Err(AiProviderProblem::InsecureHttpNotConfirmed {
                host: "10.0.0.12".to_owned()
            })
        );
        let id = book
            .create(
                "LAN Gateway",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.12:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("confirmed http allowed");
        assert!(book.get(id).expect("exists").uses_insecure_remote_http());

        // Loopback IPv4, localhost, and IPv6 are allowed without insecure flag.
        for url in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:8000/v1",
            "http://[::1]:11434/v1",
        ] {
            assert_eq!(check_base_url(url, false), Ok(()), "{url}");
            assert_eq!(ai_requires_insecure_http_confirmation(url), None, "{url}");
        }
    }

    #[test]
    fn invalid_urls_embedded_credentials_and_dangling_default_are_rejected() {
        for bad in [
            "ftp://example.com",
            "https://user:pass@api.openai.com/v1",
            "https://api.openai.com/v1?api_key=sk-123",
            "https://api.openai.com/v1#frag",
            "https://",
            "https://api.openai.com:notaport",
        ] {
            assert_eq!(
                check_base_url(bad, true),
                Err(AiProviderProblem::InvalidBaseUrl),
                "{bad}"
            );
        }

        let dangling_default = r#"{"version":1,"default_provider_id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","providers":[]}"#;
        let book: AiProviderBook = serde_json::from_str(dangling_default).expect("decodes");
        assert!(book.validate().is_err());

        let future: AiProviderBook =
            serde_json::from_str(r#"{"version":5,"providers":[]}"#).expect("decodes");
        assert!(future.validate().is_err());
    }

    #[test]
    fn multi_model_options_rules_and_slash_templates_round_trip_with_v0_6_2_compat() {
        // Legacy v0.6.2 ai_providers.json deserializes losslessly at version 1.
        let legacy = r#"{
            "version": 1,
            "default_provider_id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
            "providers": [
                {
                    "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
                    "name": "OpenAI",
                    "protocol": "openai_compatible",
                    "base_url": "https://api.openai.com/v1",
                    "model": "gpt-4.1",
                    "has_api_key": true
                }
            ]
        }"#;
        let mut book: AiProviderBook = serde_json::from_str(legacy).expect("decodes v0.6.2");
        assert_eq!(book.validate(), Ok(()));
        let id = book.providers()[0].id();
        assert!(book.providers()[0].models().is_empty());
        assert_eq!(book.providers()[0].all_models(), vec!["gpt-4.1"]);
        assert_eq!(book.providers()[0].temperature(), None);
        assert_eq!(book.providers()[0].max_output_limit(), None);
        assert_eq!(book.providers()[0].reasoning_effort(), None);
        assert_eq!(book.global_system_prompt(), None);
        assert!(book.host_system_prompts().is_empty());
        assert!(book.slash_templates().is_empty());

        // Re-serializing legacy book omits new optional fields.
        let legacy_reencoded = serde_json::to_string(&book).expect("encodes");
        for absent in [
            "models",
            "temperature",
            "max_output_limit",
            "reasoning_effort",
            "global_system_prompt",
            "host_system_prompts",
            "slash_templates",
        ] {
            assert!(!legacy_reencoded.contains(absent), "{legacy_reencoded}");
        }

        // Populate models, generation options, global/host rules, and slash templates.
        book.set_provider_models(
            id,
            [
                "gpt-4.1-mini".to_owned(),
                "o3-mini".to_owned(),
                "gpt-4.1-mini".to_owned(),
            ],
        )
        .expect("models set");
        assert_eq!(
            book.get(id).expect("exists").models(),
            &["gpt-4.1-mini", "o3-mini"]
        );
        assert_eq!(
            book.get(id).expect("exists").all_models(),
            vec!["gpt-4.1", "gpt-4.1-mini", "o3-mini"]
        );

        book.set_provider_options(id, Some(0.3), Some(8192), Some(AiReasoningEffort::High))
            .expect("options set");
        book.set_global_system_prompt(Some("Always check logs before restarting.".to_owned()))
            .expect("global rule");
        let host_id = HostId::new();
        book.set_host_system_prompt(host_id, "Production DB: read-only checks first.")
            .expect("host rule");
        let tpl_id = book
            .create_slash_template(
                "/Nginx-Check",
                "Nginx Triage",
                "Inspect nginx error logs and upstream timeouts.",
            )
            .expect("slash template");
        assert_eq!(
            book.get_slash_template(&tpl_id).expect("tpl").command,
            "nginx-check"
        );

        // Duplicate command rejected.
        assert_eq!(
            book.create_slash_template("nginx-check", "Dup", "prompt"),
            Err(AiBookProblem::DuplicateSlashCommand {
                command: "nginx-check".to_owned()
            })
        );

        // Invalid temperature / output limit rejected.
        assert_eq!(
            book.set_provider_options(id, Some(2.5), None, None),
            Err(AiBookProblem::InvalidTemperature)
        );
        assert_eq!(
            book.set_provider_options(id, Some(f32::NAN), None, None),
            Err(AiBookProblem::InvalidTemperature)
        );
        assert_eq!(
            book.set_provider_options(id, None, Some(0), None),
            Err(AiBookProblem::InvalidOutputLimit {
                max: MAX_AI_OUTPUT_LIMIT
            })
        );

        // Serialized JSON still contains zero forbidden substrings.
        let json = serde_json::to_string_pretty(&book).expect("encodes");
        for forbidden in [
            "password",
            "passphrase",
            "secret",
            "token",
            "credential",
            "private_key",
        ] {
            assert!(!json.to_ascii_lowercase().contains(forbidden), "{json}");
        }
        let decoded: AiProviderBook = serde_json::from_str(&json).expect("decodes");
        assert_eq!(decoded, book);
        assert_eq!(decoded.validate(), Ok(()));
        assert_eq!(
            decoded.host_system_prompt(host_id),
            Some("Production DB: read-only checks first.")
        );
    }

    #[test]
    fn context_window_tokens_is_optional_validated_and_estimates_known_models() {
        let mut book = AiProviderBook::new();
        let openai = book
            .create(
                "OpenAI",
                AiProtocol::OpenAiCompatible,
                "https://api.openai.com/v1",
                "gpt-4o",
                false,
                true,
            )
            .expect("created");
        let anthropic = book
            .create(
                "Anthropic",
                AiProtocol::Anthropic,
                "https://api.anthropic.com",
                "claude-sonnet-4-20250514",
                false,
                true,
            )
            .expect("created");

        // Unset by default and omitted from serialized JSON.
        assert_eq!(
            book.get(openai).expect("exists").context_window_tokens(),
            None
        );
        assert_eq!(
            book.get(openai)
                .expect("exists")
                .effective_context_window_tokens(None),
            128_000
        );
        assert_eq!(
            book.get(openai)
                .expect("exists")
                .effective_context_window_tokens(Some("gpt-4.1")),
            1_047_576
        );
        assert_eq!(
            book.get(anthropic)
                .expect("exists")
                .effective_context_window_tokens(None),
            200_000
        );
        assert_eq!(
            estimated_context_window_tokens("google/gemini-2.5-pro", AiProtocol::OpenAiCompatible),
            1_000_000
        );
        let default_json = serde_json::to_string(&book).expect("encodes");
        assert!(
            !default_json.contains("context_window_tokens"),
            "{default_json}"
        );

        // Explicit override persists and wins over model estimation.
        book.set_provider_context_window(openai, Some(256_000))
            .expect("sets context window");
        assert_eq!(
            book.get(openai).expect("exists").context_window_tokens(),
            Some(256_000)
        );
        assert_eq!(
            book.get(openai)
                .expect("exists")
                .effective_context_window_tokens(Some("gpt-4.1")),
            256_000
        );
        let json = serde_json::to_string(&book).expect("encodes");
        assert!(json.contains("\"context_window_tokens\":256000"), "{json}");
        let decoded: AiProviderBook = serde_json::from_str(&json).expect("decodes");
        assert_eq!(decoded, book);
        assert_eq!(decoded.validate(), Ok(()));

        // Zero and over-max values are rejected.
        assert_eq!(
            book.set_provider_context_window(openai, Some(0)),
            Err(AiContextWindowProblem::OutOfRange {
                max: MAX_AI_CONTEXT_WINDOW_TOKENS
            })
        );
        assert_eq!(
            book.set_provider_context_window(openai, Some(MAX_AI_CONTEXT_WINDOW_TOKENS + 1)),
            Err(AiContextWindowProblem::OutOfRange {
                max: MAX_AI_CONTEXT_WINDOW_TOKENS
            })
        );
    }
}
