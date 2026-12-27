//! The file the saved commands live in.
//!
//! The store reads and writes the library. Loading it starts nothing: no pane, no
//! shell and no command. A newer or damaged file is reported and left exactly as it
//! was, rather than replaced with an empty library — the caller decides whether to
//! keep a broken file for repair or to save something else over it, and a store that
//! quietly answered "no snippets" would make replacing it look like a normal save.
//!
//! The file holds names and command bodies only. A document with a field that names a
//! credential is refused by the shared versioned reader, so a hand-edited library
//! cannot turn this file into a place passwords are kept.

use std::path::{Path, PathBuf};

use shellune_core::{SNIPPETS_MAX_FORMAT_VERSION, SnippetBook};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the snippet file inside the data directory.
pub const FILE_NAME: &str = "snippets.json";

const LABEL: &str = "saved commands";

/// A snippet library at a known location.
#[derive(Clone, Debug)]
pub struct SnippetStore {
    root: PathBuf,
}

impl SnippetStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store beside the hosts, the workspace and the preferences.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the library lives in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The library file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the library.
    ///
    /// A missing file is a first run and yields an empty library. Reading does not
    /// insert anything into a terminal and does not start a process.
    ///
    /// # Errors
    ///
    /// Returns the read failure, the corruption (a record this build would refuse, a
    /// repeated id, a credential-shaped field) or the unsupported-version failure. The
    /// file is left as it was.
    pub fn load(&self) -> Result<SnippetBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            SNIPPETS_MAX_FORMAT_VERSION,
            LABEL,
            |book: &SnippetBook| book.validate(),
        )
    }

    /// Writes the library atomically.
    ///
    /// # Errors
    ///
    /// Returns a directory, write, replace or encode failure. The previous file stays
    /// in place, so a failed save never leaves half a library behind.
    pub fn save(&self, book: &SnippetBook) -> Result<(), PersistError> {
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| PersistError::Encode {
            label: LABEL,
            reason: error.to_string(),
        })?;
        save_versioned(&self.root, FILE_NAME, LABEL, &bytes)
    }
}
