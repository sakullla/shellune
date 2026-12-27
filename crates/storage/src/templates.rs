//! Device-local layout templates. Separate from both startup recovery and portable data.

pub mod bookmarks;

use crate::{StorageLock, store};
use serde::{Deserialize, Serialize};
use shellune_core::WorkspaceSnapshot;
use std::path::Path;

const FILE: &str = "layout_templates.json";
const LABEL: &str = "layout templates";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutTemplate {
    pub name: String,
    pub layout: WorkspaceSnapshot,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Templates {
    version: u32,
    entries: Vec<LayoutTemplate>,
}

impl Default for Templates {
    fn default() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("Enter a name for the template")]
    InvalidName,
    #[error("That template name is already in use")]
    Duplicate,
    #[error("The template changed in another window")]
    Changed,
    #[error("{0}")]
    Storage(String),
}

impl Templates {
    #[must_use]
    pub fn entries(&self) -> &[LayoutTemplate] {
        &self.entries
    }

    fn check(&self) -> Result<(), TemplateError> {
        let mut names = std::collections::HashSet::new();
        for template in &self.entries {
            if template.name.is_empty()
                || template.name != template.name.trim()
                || template.name.chars().any(char::is_control)
            {
                return Err(TemplateError::InvalidName);
            }
            if !names.insert(template.name.to_lowercase()) {
                return Err(TemplateError::Duplicate);
            }
            let layout = &template.layout;
            layout.validate().map_err(TemplateError::Storage)?;
            if layout.windows().len() != 1
                || layout.tabs().is_empty()
                || !layout.restore(|_| true).issues().is_empty()
            {
                return Err(TemplateError::Storage("Invalid template layout".into()));
            }
        }
        Ok(())
    }

    /// # Errors
    /// Rejects unreadable, invalid or unsupported files without modifying them.
    pub fn load(root: &Path) -> Result<Self, TemplateError> {
        store::load_versioned(root, FILE, 1, LABEL, |library: &Self| {
            library.check().map_err(|error| error.to_string())
        })
        .map_err(|error| TemplateError::Storage(error.to_string()))
    }

    /// Insert, replace or remove exactly the entry the user previewed. Other
    /// windows may have changed the library since this manager was opened.
    ///
    /// # Errors
    /// Conflicts and failed writes leave the previous file intact.
    pub fn update(
        root: &Path,
        original: Option<&LayoutTemplate>,
        replacement: Option<LayoutTemplate>,
    ) -> Result<Self, TemplateError> {
        let _lock = StorageLock::acquire(root)
            .map_err(|error| TemplateError::Storage(error.to_string()))?;
        let mut library = Self::load(root)?;
        if let Some(original) = original {
            let index = library
                .entries
                .iter()
                .position(|entry| entry == original)
                .ok_or(TemplateError::Changed)?;
            library.entries.remove(index);
        }
        if let Some(entry) = replacement {
            library.entries.insert(0, entry);
        }
        library.check()?;
        let bytes = serde_json::to_vec_pretty(&library)
            .map_err(|error| TemplateError::Storage(error.to_string()))?;
        store::save_versioned(root, FILE, LABEL, &bytes)
            .map_err(|error| TemplateError::Storage(error.to_string()))?;
        Ok(library)
    }
}
