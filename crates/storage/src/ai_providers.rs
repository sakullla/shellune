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
