//! This computer's terminal output index. Unlike the host book this is never
//! part of portable data. A record refers to a file, never to its contents.

use crate::{StorageLock, store};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const FILE: &str = "session_logs.json";
const SCAN_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum byte span per indexed display line so giant single-line logs stay bounded
/// per virtualized row and never stall layout or text shaping.
pub const MAX_INDEXED_LINE_BYTES: usize = 4096;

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

/// Line-offset index for streaming multi-MB session log files into a virtualized viewer (R4).
///
/// Indexing streams in fixed 64 KiB chunks and retains only `u64` byte offsets (8 bytes
/// per line), allowing arbitrary visible ranges to be read on demand via a single seek.
#[derive(Clone, Debug)]
pub struct LogFileIndex {
    path: PathBuf,
    file_len: u64,
    has_escape: bool,
    line_offsets: Vec<u64>,
}

impl LogFileIndex {
    /// Validates `path` (regular `.log` file) and builds a line-offset index in streaming chunks.
    pub fn build(path: &Path) -> std::io::Result<Self> {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || path.extension().is_none_or(|ext| ext != "log") {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let mut file = std::fs::File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len == 0 {
            return Ok(Self {
                path: path.to_path_buf(),
                file_len: 0,
                has_escape: false,
                line_offsets: Vec::new(),
            });
        }
        let mut line_offsets = Vec::new();
        let mut has_escape = false;
        let mut buf = vec![0u8; SCAN_CHUNK_BYTES];
        let mut offset: u64 = 0;
        let mut current_line_start: u64 = 0;
        let mut awaiting_start = true;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for (i, &byte) in buf[..n].iter().enumerate() {
                let pos = offset + i as u64;
                if byte == 0x1b {
                    has_escape = true;
                }
                if awaiting_start {
                    line_offsets.push(pos);
                    current_line_start = pos;
                    awaiting_start = false;
                } else if pos.saturating_sub(current_line_start) >= MAX_INDEXED_LINE_BYTES as u64
                    && (byte & 0xC0) != 0x80
                    && byte != b'\n'
                    && byte != b'\r'
                {
                    // Wrap overly long lines at a UTF-8 lead byte boundary.
                    line_offsets.push(pos);
                    current_line_start = pos;
                }
                if byte == b'\n' {
                    awaiting_start = true;
                }
            }
            offset += n as u64;
        }
        Ok(Self {
            path: path.to_path_buf(),
            file_len: offset,
            has_escape,
            line_offsets,
        })
    }

    /// Number of indexed display lines.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.line_offsets.len()
    }

    /// Total byte length observed when indexing.
    #[must_use]
    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Whether the file contained any ANSI/OSC escape byte (`0x1b`).
    #[must_use]
    pub fn has_escape(&self) -> bool {
        self.has_escape
    }

    /// Byte offset of display line `index`, if in bounds.
    #[must_use]
    pub fn line_offset(&self, index: usize) -> Option<u64> {
        self.line_offsets.get(index).copied()
    }

    /// Reads `count` consecutive display lines starting at `start` with a single seek.
    pub fn read_lines(&self, start: usize, count: usize) -> std::io::Result<Vec<String>> {
        if count == 0 || start >= self.line_offsets.len() {
            return Ok(Vec::new());
        }
        let end = (start + count).min(self.line_offsets.len());
        let byte_start = self.line_offsets[start];
        let byte_end = if end < self.line_offsets.len() {
            self.line_offsets[end]
        } else {
            self.file_len
        };
        let span = usize::try_from(byte_end.saturating_sub(byte_start)).unwrap_or(0);
        let mut file = std::fs::File::open(&self.path)?;
        file.seek(SeekFrom::Start(byte_start))?;
        let mut raw = vec![0u8; span];
        file.read_exact(&mut raw)?;
        let mut lines = Vec::with_capacity(end - start);
        for idx in start..end {
            let rel_start = (self.line_offsets[idx] - byte_start) as usize;
            let rel_end = if idx + 1 < end {
                (self.line_offsets[idx + 1] - byte_start) as usize
            } else {
                raw.len()
            };
            let mut slice = &raw[rel_start..rel_end];
            if let Some(stripped) = slice.strip_suffix(b"\n") {
                slice = stripped;
            }
            if let Some(stripped) = slice.strip_suffix(b"\r") {
                slice = stripped;
            }
            lines.push(String::from_utf8_lossy(slice).into_owned());
        }
        Ok(lines)
    }
}
