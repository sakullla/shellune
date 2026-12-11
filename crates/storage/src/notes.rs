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

#[cfg(test)]
mod tests {
    use super::*;
    use shellune_core::{GroupPath, HostId, NoteScope};

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shellune-notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_loads_as_empty_and_saved_notes_round_trip_with_private_permissions() {
        let dir = scratch("round-trip");
        let store = NoteStore::at(&dir);
        assert!(store.load().expect("missing is empty").is_empty());

        let mut book = NoteBook::new();
        let host = HostId::new();
        book.create(
            "Global Ops",
            ["ops".to_owned()],
            NoteScope::Global,
            "```bash\ndf -h\n```",
            100,
        )
        .expect("global");
        book.create(
            "Host Ops",
            ["nginx".to_owned()],
            NoteScope::Host { host_id: host },
            "Check `/etc/nginx`",
            101,
        )
        .expect("host");
        book.create(
            "Group Ops",
            [],
            NoteScope::Group {
                group_path: GroupPath::parse("Prod/Web").expect("path"),
            },
            "Rolling restart",
            102,
        )
        .expect("group");

        store.save(&book).expect("saves");
        let loaded = store.load().expect("loads");
        assert_eq!(loaded, book);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(store.path())
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "notes.json must be 0o600");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_newer_version_and_secret_key_files_are_refused_and_left_untouched() {
        let dir = scratch("errors");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = NoteStore::at(&dir);

        // Corrupt JSON
        std::fs::write(store.path(), b"{broken").expect("write");
        assert!(matches!(store.load(), Err(PersistError::Corrupt { .. })));
        assert_eq!(
            std::fs::read(store.path()).expect("still there"),
            b"{broken"
        );

        // Unsupported newer version
        let newer = r#"{"version":9,"notes":[]}"#;
        std::fs::write(store.path(), newer).expect("write");
        assert!(matches!(
            store.load(),
            Err(PersistError::UnsupportedVersion { found: 9, .. })
        ));
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("still there"),
            newer
        );

        // Secret key injected (value must not leak into error)
        let secret_doc = br#"{"version":1,"notes":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","title":"oops","body":"hi","password":"super-secret-value"}]}"#;
        std::fs::write(store.path(), secret_doc).expect("write");
        let err = store.load().expect_err("secret key refused").to_string();
        assert!(err.contains("password"), "{err}");
        assert!(!err.contains("super-secret-value"), "{err}");

        // Invalid record (blank title)
        let blank = br#"{"version":1,"notes":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","title":"   ","body":"hi"}]}"#;
        std::fs::write(store.path(), blank).expect("write");
        assert!(matches!(store.load(), Err(PersistError::Corrupt { .. })));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn custom_note_templates_persist_and_load_v0_6_2_notes_losslessly() {
        let dir = scratch("templates-compat");
        std::fs::create_dir_all(&dir).expect("dir");
        let store = NoteStore::at(&dir);

        let legacy = br#"{"version":1,"notes":[{"id":"6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e","title":"Legacy","tags":["ops"],"scope":{"kind":"global"},"body":"ok","updated_unix":10}]}"#;
        std::fs::write(store.path(), legacy).expect("write legacy");
        let mut book = store.load().expect("loads v0.6.2");
        assert!(book.templates().is_empty());

        let tpl_id = book
            .create_template(
                "Runbook",
                "Runbook: {{service}}",
                ["ops".to_owned()],
                "## Steps\n- [ ] Verify\n",
            )
            .expect("template");
        store.save(&book).expect("saves");
        let reloaded = store.load().expect("reloads");
        assert_eq!(reloaded, book);
        assert!(reloaded.get_template(&tpl_id).is_some());

        let _ = std::fs::remove_dir_all(dir);
    }
}
