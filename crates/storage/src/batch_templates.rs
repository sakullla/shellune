//! Local, versioned task templates. Existing tasks and log files never change here.
use crate::{StorageLock, store};
use serde::{Deserialize, Serialize};
use shellune_core::batch_templates::BatchTemplate;
use std::{collections::HashSet, path::Path};

const FILE: &str = "batch_templates.json";
const LABEL: &str = "batch templates";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Library {
    version: u32,
    entries: Vec<BatchTemplate>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("That template name is already in use")]
    Duplicate,
    #[error("The template has changed or was deleted. Reload before continuing")]
    Changed,
    #[error("{0}")]
    Storage(String),
}

impl Library {
    fn validate(&self) -> Result<(), Error> {
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        for entry in &self.entries {
            entry
                .parameters()
                .map_err(|e| Error::Storage(e.to_string()))?;
            if !names.insert(entry.name.to_lowercase()) {
                return Err(Error::Duplicate);
            }
            if !ids.insert(entry.id) {
                return Err(Error::Storage("Duplicate template ID".into()));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn entries(&self) -> &[BatchTemplate] {
        &self.entries
    }

    pub fn load(root: &Path) -> Result<Self, Error> {
        store::load_versioned(root, FILE, 1, LABEL, |library: &Self| {
            library.validate().map_err(|e| e.to_string())
        })
        .map_err(|e| Error::Storage(e.to_string()))
    }

    /// Compare the exact revision the user saw under the storage lock. Leave
    /// other edits intact and reject stale changes, including stale deletes.
    pub fn update(
        root: &Path,
        original: Option<&BatchTemplate>,
        replacement: Option<BatchTemplate>,
    ) -> Result<Self, Error> {
        let _guard = StorageLock::acquire(root).map_err(|e| Error::Storage(e.to_string()))?;
        let mut library = Self::load(root)?;
        if let Some(old) = original {
            let i = library
                .entries
                .iter()
                .position(|item| item == old)
                .ok_or(Error::Changed)?;
            if replacement.as_ref().is_some_and(|new| new.id != old.id) {
                return Err(Error::Changed);
            }
            library.entries.remove(i);
        }
        if let Some(new) = replacement {
            library.entries.insert(0, new);
        }
        library.validate()?;
        let bytes =
            serde_json::to_vec_pretty(&library).map_err(|e| Error::Storage(e.to_string()))?;
        store::save_versioned(root, FILE, LABEL, &bytes)
            .map_err(|e| Error::Storage(e.to_string()))?;
        Ok(library)
    }
}
