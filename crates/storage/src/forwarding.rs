//! The file the forwarding rules live in.
//!
//! Loading is strict and saving is atomic, same as the host file. A missing file
//! is an empty book. A newer file is left untouched. Restoring the book does not
//! bind a port: the rules are the saved configuration and nothing else.

use std::path::{Path, PathBuf};

use shellune_core::{FORWARD_MAX_FORMAT_VERSION, ForwardBook};

use crate::error::PersistError;
use crate::store::{load_versioned, save_versioned};

/// Name of the forwarding file inside the data directory.
pub const FILE_NAME: &str = "forwards.json";

const LABEL: &str = "forwarding rules";

/// A forwarding file at a known location.
#[derive(Clone, Debug)]
pub struct ForwardStore {
    root: PathBuf,
}

impl ForwardStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A store beside the host records in the per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// The directory the rules live in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The rule file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the rules.
    ///
    /// A missing file is a first run and yields an empty book. No listener is opened.
    ///
    /// # Errors
    ///
    /// Returns the read failure, the corruption, or the unsupported-version failure.
    /// In every case the file that was there is left as it was.
    pub fn load(&self) -> Result<ForwardBook, PersistError> {
        load_versioned(
            &self.root,
            FILE_NAME,
            FORWARD_MAX_FORMAT_VERSION,
            LABEL,
            ForwardBook::validate,
        )
    }

    /// Writes the rules atomically.
    ///
    /// # Errors
    ///
    /// Returns a directory, write, replace or encode failure. The previous file
    /// stays in place, and nothing is bound.
    pub fn save(&self, book: &ForwardBook) -> Result<(), PersistError> {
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
    use shellune_core::{Endpoint, FORWARD_FORMAT_VERSION, ForwardRule, HostId};

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shellune-forwards-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn format_1_stays_byte_identical_and_auto_start_upgrades_to_format_2() {
        let dir = scratch("v1-v2");
        let store = ForwardStore::at(&dir);
        let host = HostId::new();
        let mut book = ForwardBook::new();
        let rule = ForwardRule::local(
            host,
            Endpoint::loopback(8080).expect("listen"),
            Endpoint::new("db.internal", 5432).expect("target"),
        );
        let id = rule.id();
        book.insert(rule).expect("insert");
        store.save(&book).expect("saves v1");
        let v1_bytes = std::fs::read_to_string(store.path()).expect("reads v1");
        assert!(v1_bytes.contains("\"version\": 1"), "{v1_bytes}");
        assert!(!v1_bytes.contains("auto_start"), "{v1_bytes}");

        // Round-trip v1 byte-for-byte.
        let reloaded = store.load().expect("loads v1");
        assert_eq!(reloaded.version(), FORWARD_FORMAT_VERSION);
        store.save(&reloaded).expect("resaves v1");
        assert_eq!(std::fs::read_to_string(store.path()).expect("v1"), v1_bytes);

        // Enable auto_start -> format 2, refused by a format 1 reader without modifying the file.
        let mut updated = reloaded.rule(id).expect("rule").clone();
        updated.set_auto_start(true);
        book.update(updated).expect("update");
        store.save(&book).expect("saves v2");
        let v2_bytes = std::fs::read_to_string(store.path()).expect("reads v2");
        assert!(v2_bytes.contains("\"version\": 2"), "{v2_bytes}");
        assert!(v2_bytes.contains("\"auto_start\": true"), "{v2_bytes}");
        assert_eq!(store.load().expect("loads v2"), book);

        let err = load_versioned(&dir, FILE_NAME, 1, LABEL, ForwardBook::validate)
            .expect_err("format 1 reader refuses format 2");
        assert!(
            matches!(
                err,
                PersistError::UnsupportedVersion {
                    found: 2,
                    supported: 1,
                    ..
                }
            ),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("untouched"),
            v2_bytes
        );

        // Clearing auto_start writes exact v1 bytes again.
        let mut cleared = book.rule(id).expect("rule").clone();
        cleared.set_auto_start(false);
        book.update(cleared).expect("update");
        store.save(&book).expect("saves v1 again");
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("v1 again"),
            v1_bytes
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
