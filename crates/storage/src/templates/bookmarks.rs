//! Personal directory bookmarks remain on this device. Temporary connections
//! have no persistent key and never enter this document.

use crate::{StorageLock, store};
use serde::{Deserialize, Serialize};
use shellune_core::{HostConfig, HostId, normalize_path};
use std::path::Path;

const FILE: &str = "directory_bookmarks.json";
const LABEL: &str = "directory bookmarks";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Location {
    Local,
    Ssh {
        id: HostId,
        address: String,
        port: u16,
        user: String,
        jumps: Vec<HostId>,
    },
}

impl Location {
    #[must_use]
    pub fn ssh(host: &HostConfig) -> Self {
        Self::Ssh {
            id: host.id(),
            address: host.address().into(),
            port: host.port().get(),
            user: host.user().into(),
            jumps: host.jumps().to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bookmark {
    pub name: String,
    pub path: String,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Invalid bookmark name or path")]
    Invalid,
    #[error("This directory is already bookmarked")]
    Duplicate,
    #[error("Bookmarks changed in another window")]
    Changed,
    #[error("{0}")]
    Storage(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Library {
    version: u32,
    entries: Vec<(Location, Bookmark)>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

impl Library {
    fn read(root: &Path) -> Result<Self, Error> {
        store::load_versioned(root, FILE, 1, LABEL, |library: &Self| {
            for (_, entry) in &library.entries {
                entry.check().map_err(|error| error.to_string())?;
            }
            Ok(())
        })
        .map_err(|e| Error::Storage(e.to_string()))
    }

    fn at(&self, location: &Location) -> Vec<Bookmark> {
        self.entries
            .iter()
            .filter(|(key, _)| key == location)
            .map(|(_, entry)| entry.clone())
            .collect()
    }
}

impl Bookmark {
    fn check(&self) -> Result<(), Error> {
        if self.name.trim().is_empty()
            || self.name.trim() != self.name
            || self.name.chars().any(char::is_control)
            || !self.path.starts_with('/')
            || self.path.contains('\0')
            || normalize_path(&self.path) != self.path
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// # Errors
    /// Rejects unreadable, damaged or unsupported documents.
    pub fn load(root: &Path, location: &Location) -> Result<Vec<Self>, Error> {
        Ok(Library::read(root)?.at(location))
    }

    /// Edits one displayed collection, or the same list in memory for a temporary connection.
    ///
    /// # Errors
    /// Rejects a stale selection, duplicate path, or invalid input.
    pub fn edited(
        entries: &[Self],
        original: Option<&Self>,
        replacement: Option<Self>,
    ) -> Result<Vec<Self>, Error> {
        let mut next = entries.to_vec();
        let index = if let Some(original) = original {
            let at = next
                .iter()
                .position(|item| item == original)
                .ok_or(Error::Changed)?;
            next.remove(at);
            at
        } else {
            0
        };
        if let Some(entry) = replacement {
            entry.check()?;
            if next.iter().any(|item| item.path == entry.path) {
                return Err(Error::Duplicate);
            }
            next.insert(index, entry);
        }
        Ok(next)
    }

    /// # Errors
    /// A stale edit or write error leaves the original document in place.
    pub fn update(
        root: &Path,
        location: &Location,
        original: Option<&Self>,
        replacement: Option<Self>,
    ) -> Result<Vec<Self>, Error> {
        let _lock = StorageLock::acquire(root).map_err(|e| Error::Storage(e.to_string()))?;
        let mut library = Library::read(root)?;
        let next = Self::edited(&library.at(location), original, replacement)?;
        library.entries.retain(|(key, _)| key != location);
        library
            .entries
            .extend(next.iter().cloned().map(|entry| (location.clone(), entry)));
        let bytes =
            serde_json::to_vec_pretty(&library).map_err(|e| Error::Storage(e.to_string()))?;
        store::save_versioned(root, FILE, LABEL, &bytes)
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_bookmarks_keep_hosts_endpoints_and_local_paths_separate() {
        let root = std::env::temp_dir().join(format!("bookmarks-{}", HostId::new()));
        let mut a = HostConfig::new("web", "a.example", 22, "deploy").unwrap();
        let b = HostConfig::new("web", "b.example", 22, "deploy").unwrap();
        let first = Location::ssh(&a);
        let second = Location::ssh(&b);
        let entries = [
            (first.clone(), "/var/log"),
            (second, "/app/logs"),
            (Location::Local, "/项目 甲/日志"),
        ];
        for (location, path) in &entries {
            Bookmark::update(
                &root,
                location,
                None,
                Some(Bookmark {
                    name: "日志".into(),
                    path: path.to_string(),
                }),
            )
            .unwrap();
        }
        for (location, path) in &entries {
            let loaded = Bookmark::load(&root, location).unwrap();
            assert_eq!(loaded.len(), 1);
            assert_eq!(&loaded[0].path, path);
        }
        a.set_user("new").unwrap();
        assert!(
            Bookmark::load(&root, &Location::ssh(&a))
                .unwrap()
                .is_empty()
        );
        a.set_user("deploy").unwrap();
        a.set_address("b.example").unwrap();
        assert!(
            Bookmark::load(&root, &Location::ssh(&a))
                .unwrap()
                .is_empty()
        );
        let old = Bookmark::load(&root, &first).unwrap().remove(0);
        let renamed = Bookmark {
            name: "Logs".into(),
            ..old.clone()
        };
        Bookmark::update(&root, &first, Some(&old), Some(renamed.clone())).unwrap();
        assert_eq!(
            Bookmark::update(&root, &first, Some(&old), None),
            Err(Error::Changed)
        );
        assert_eq!(
            Bookmark::load(&root, &first).unwrap(),
            vec![renamed.clone()]
        );
        Bookmark::update(&root, &first, Some(&renamed), None).unwrap();
        assert!(Bookmark::load(&root, &first).unwrap().is_empty());
        for invalid in ["{", r#"{"version":99,"entries":[]}"#] {
            std::fs::write(root.join(FILE), invalid).unwrap();
            assert!(Bookmark::update(&root, &first, None, Some(old.clone())).is_err());
            assert_eq!(std::fs::read_to_string(root.join(FILE)).unwrap(), invalid);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
