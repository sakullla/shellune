//! This computer's terminal output index. Unlike the host book this is never
//! part of portable data. A record refers to a file, never to its contents.

use crate::{StorageLock, store};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "session_logs.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogOutcome {
    /// Written before the first output. A crash leaves this state, never "saved".
    Unfinished,
    Saved,
    Partial(u64),
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub source: String,
    pub target: String,
    /// A redacted ProxyCommand can make two different hosts look identical.
    /// Older entries without a known host remain visible in the unfiltered list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_host_id: Option<shellune_core::HostId>,
    pub started_at: u64,
    pub path: PathBuf,
    pub raw: bool,
    pub outcome: LogOutcome,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionLogs {
    version: u32,
    pub directory: Option<PathBuf>,
    pub raw: bool,
    pub entries: Vec<LogEntry>,
}

impl Default for SessionLogs {
    fn default() -> Self {
        Self {
            version: 1,
            directory: None,
            raw: false,
            entries: Vec::new(),
        }
    }
}

impl SessionLogs {
    pub fn load(root: &Path) -> Result<Self, String> {
        store::load_versioned(root, FILE, 1, "session logs", |logs: &Self| {
            if logs.entries.iter().any(|entry| {
                !entry.path.is_absolute()
                    || entry
                        .path
                        .extension()
                        .is_none_or(|extension| extension != "log")
            }) || logs
                .directory
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            {
                return Err("Invalid session log path".into());
            }
            Ok(())
        })
        .map_err(|error| error.to_string())
    }

    /// Update only the selected property or entry. Reload under the same lock as
    /// the atomic write so two windows cannot overwrite one another's history.
    pub fn update(root: &Path, edit: impl FnOnce(&mut Self)) -> Result<Self, String> {
        let _lock = StorageLock::acquire(root).map_err(|error| error.to_string())?;
        let mut logs = Self::load(root)?;
        edit(&mut logs);
        let bytes = serde_json::to_vec(&logs).map_err(|error| error.to_string())?;
        store::write_atomic_file(root, FILE, &bytes).map_err(|error| error.to_string())?;
        Ok(logs)
    }

    #[must_use]
    pub fn directory(&self, root: &Path) -> PathBuf {
        self.directory
            .clone()
            .unwrap_or_else(|| root.join("session-logs"))
    }

    /// Only create the default directory. A missing custom directory may be a
    /// disconnected drive, and must not be recreated on the wrong volume.
    pub fn prepare_directory(&self, root: &Path) -> Result<PathBuf, String> {
        let directory = self.directory(root);
        if self.directory.is_none() {
            store::ensure_private_dir(&directory).map_err(|error| error.to_string())?;
        }
        Ok(directory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_logs_are_private_local_metadata_and_removal_preserves_the_file() {
        let root = std::env::temp_dir().join(format!("shellune-log-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let logs = SessionLogs::load(&root).unwrap();
        assert!(!root.exists());
        assert!(!logs.raw);
        let path = logs.prepare_directory(&root).unwrap().join("test.log");
        std::fs::write(&path, b"secret terminal output").unwrap();
        SessionLogs::update(&root, |logs| {
            logs.entries.push(LogEntry {
                source: "build".into(),
                target: "admin@box:22".into(),
                proxy_host_id: None,
                started_at: 7,
                path: path.clone(),
                raw: false,
                outcome: LogOutcome::Unfinished,
            })
        })
        .unwrap();
        SessionLogs::update(&root, |logs| logs.raw = true).unwrap();
        let restored = SessionLogs::load(&root).unwrap();
        assert_eq!(restored.entries[0].outcome, LogOutcome::Unfinished);
        assert!(restored.raw);
        assert!(
            !std::fs::read_to_string(root.join(FILE))
                .unwrap()
                .contains("secret terminal output")
        );
        SessionLogs::update(&root, |logs| logs.entries.clear()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"secret terminal output");
        std::fs::write(root.join(FILE), "damaged").unwrap();
        assert!(SessionLogs::update(&root, |logs| logs.raw = false).is_err());
        assert_eq!(std::fs::read_to_string(root.join(FILE)).unwrap(), "damaged");
        std::fs::remove_dir_all(root).unwrap();
    }
}
