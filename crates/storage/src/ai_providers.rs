//! Atomic, versioned persistence for non-secret AI provider metadata
//! (`ai_providers.json`, R5).
//!
//! Actual API keys are stored exclusively in [`crate::VaultStore`] and never
//! appear here. Any field matching `SECRET_KEYS` is rejected on load without
//! echoing its value or modifying the file on disk.

use std::path::{Path, PathBuf};

use shellune_core::{AI_PROVIDERS_FORMAT_VERSION, AiProviderBook};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the AI providers file inside the data directory.
pub const FILE_NAME: &str = "ai_providers.json";

const LABEL: &str = "AI providers";

/// An AI provider book at a known location.
#[derive(Clone, Debug)]
pub struct AiProviderStore {
    root: PathBuf,
}

impl AiProviderStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the file lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `ai_providers.json` file path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the AI provider configurations strictly.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, unsupported version,
    /// secret-key, or validation failure.
    pub fn load(&self) -> Result<AiProviderBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            AI_PROVIDERS_FORMAT_VERSION,
            LABEL,
            AiProviderBook::validate,
        )
    }

    /// Writes the AI provider configurations atomically under
    /// [`crate::StorageLock`] with private permissions (`0o600` on Unix).
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] if validation, encoding, or atomic write fails.
    pub fn save(&self, book: &AiProviderBook) -> Result<(), PersistError> {
        book.validate().map_err(|reason| PersistError::Encode {
            label: LABEL,
            reason,
        })?;
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::AiProtocol;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shellune-ai-providers-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_loads_empty_and_saved_providers_round_trip_with_0600_mode() {
        let dir = scratch("round-trip");
        let store = AiProviderStore::at(&dir);
        assert!(store.load().expect("empty").is_empty());

        let mut book = AiProviderBook::new();
        book.create(
            "OpenAI",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1",
            "gpt-4.1",
            false,
            true,
        )
        .expect("openai");
        book.create(
            "Anthropic",
            AiProtocol::Anthropic,
            "https://api.anthropic.com",
            "claude-sonnet-4-20250514",
            false,
            true,
        )
        .expect("anthropic");

        let responses = book
            .create(
                "OpenAI Responses",
                AiProtocol::OpenAiResponses,
                "https://api.openai.com/v1/responses",
                "gpt-4.1",
                false,
                false,
            )
            .expect("responses");

        store.save(&book).expect("saves");
        let loaded = store.load().expect("loads");
        assert_eq!(loaded, book);
        assert_eq!(loaded.version(), AI_PROVIDERS_FORMAT_VERSION);
        assert_eq!(
            loaded
                .get(responses)
                .expect("responses provider")
                .protocol(),
            AiProtocol::OpenAiResponses
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn secret_key_corrupt_and_unsupported_version_are_refused() {
        let dir = scratch("errors");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = AiProviderStore::at(&dir);

        let with_token = br#"{"version":1,"providers":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"x","protocol":"openai_compatible","base_url":"https://api.openai.com/v1","model":"gpt-4.1","token":"sk-live-secret"}]}"#;
        std::fs::write(store.path(), with_token).expect("write");
        let err = store.load().expect_err("token field refused").to_string();
        assert!(err.contains("token"), "{err}");
        assert!(!err.contains("sk-live-secret"), "{err}");

        std::fs::write(store.path(), br#"{"version":42,"providers":[]}"#).expect("write");
        assert!(matches!(
            store.load(),
            Err(PersistError::UnsupportedVersion { found: 42, .. })
        ));

        std::fs::write(store.path(), b"not-json").expect("write");
        assert!(matches!(store.load(), Err(PersistError::Corrupt { .. })));

        // Unconfirmed non-loopback http:// rejected on load too.
        let unconfirmed = br#"{"version":1,"providers":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","name":"lan","protocol":"openai_compatible","base_url":"http://192.168.1.10:8080/v1","model":"llama3"}]}"#;
        std::fs::write(store.path(), unconfirmed).expect("write");
        assert!(matches!(store.load(), Err(PersistError::Corrupt { .. })));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn extended_models_options_rules_and_slash_templates_persist_with_zero_secret_violations() {
        let dir = scratch("extended-fields");
        let store = AiProviderStore::at(&dir);
        let mut book = AiProviderBook::new();
        let id = book
            .create(
                "OpenAI",
                AiProtocol::OpenAiCompatible,
                "https://api.openai.com/v1",
                "gpt-4.1",
                false,
                true,
            )
            .expect("provider");
        book.set_provider_models(id, ["gpt-4.1-mini".to_owned(), "o3-mini".to_owned()])
            .expect("models");
        book.set_provider_options(
            id,
            Some(0.4),
            Some(8192),
            Some(shellune_core::AiReasoningEffort::High),
        )
        .expect("options");
        book.set_global_system_prompt(Some("Prefer read-only inspection first.".to_owned()))
            .expect("global");
        book.set_host_system_prompt(shellune_core::HostId::new(), "Prod host rule")
            .expect("host rule");
        book.create_slash_template("triage", "Triage", "Inspect logs first.")
            .expect("slash");

        store.save(&book).expect("saves");
        let loaded = store.load().expect("loads without secret-key violation");
        assert_eq!(loaded, book);

        let _ = std::fs::remove_dir_all(dir);
    }
}
