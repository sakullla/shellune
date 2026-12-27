//! Atomic, versioned persistence for Runbook notes (`notes.json`, R2, R4).
//!
//! Loading is strict: a damaged file, a higher format version, a record this
//! build would refuse to create, or any field matching `SECRET_KEYS` is
//! reported without modifying the file on disk. Saving uses `StorageLock`,
//! `0o600` permissions on Unix, fsync, and atomic rename.

use std::path::{Path, PathBuf};

use shellune_core::{NOTES_FORMAT_VERSION, NoteBook};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the Runbook notes file inside the data directory.
pub const FILE_NAME: &str = "notes.json";

const LABEL: &str = "runbook notes";

/// A Runbook note library at a known location.
#[derive(Clone, Debug)]
pub struct NoteStore {
    root: PathBuf,
}

impl NoteStore {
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

    /// The `notes.json` file path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the Runbook notes library.
    ///
    /// A missing file yields an empty library. Damaged JSON, unknown higher
    /// format versions, invalid records, and `SECRET_KEYS` fields are refused
    /// without touching the file on disk.
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] on read, parse, version, secret-key, or
    /// validation failure.
    pub fn load(&self) -> Result<NoteBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            NOTES_FORMAT_VERSION,
            LABEL,
            NoteBook::validate,
        )
    }

    /// Writes the Runbook notes library atomically under [`crate::StorageLock`]
    /// with private permissions (`0o600` on Unix).
    ///
    /// # Errors
    ///
    /// Returns [`PersistError`] if encoding or atomic persistence fails.
    pub fn save(&self, book: &NoteBook) -> Result<(), PersistError> {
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
