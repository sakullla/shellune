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

use crate::ids::AiProviderId;

/// The format version this build writes for `ai_providers.json`.
pub const AI_PROVIDERS_FORMAT_VERSION: u32 = 1;

/// Maximum length of a provider display name, in characters.
pub const MAX_AI_PROVIDER_NAME_CHARS: usize = 64;

/// Maximum length of a provider base URL, in characters.
pub const MAX_AI_BASE_URL_CHARS: usize = 512;

/// Maximum length of a model identifier, in characters.
pub const MAX_AI_MODEL_CHARS: usize = 128;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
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

/// Non-secret metadata for one configured AI model provider (R5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiProviderConfig {
    id: AiProviderId,
    name: String,
    protocol: AiProtocol,
    base_url: String,
    model: String,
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

    /// Model identifier sent to the provider.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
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

    /// Validates this provider record strictly.
    ///
    /// # Errors
    ///
    /// Returns [`AiProviderProblem`] if any field is unusable.
    pub fn validate(&self) -> Result<(), AiProviderProblem> {
        check_provider_name(&self.name)?;
        check_base_url(&self.base_url, self.allow_insecure_http)?;
        check_model(&self.model)?;
        Ok(())
    }
}

/// A versioned collection of non-secret AI provider configurations (`ai_providers.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiProviderBook {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_provider_id: Option<AiProviderId>,
    #[serde(default)]
    providers: Vec<AiProviderConfig>,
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
}
