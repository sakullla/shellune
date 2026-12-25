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

    #[test]
    fn log_file_index_streams_multi_mb_logs_and_wraps_long_utf8_lines_safely() {
        let root =
            std::env::temp_dir().join(format!("shellune-log-line-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Multi-MB log (~3.2 MiB, 50,000 lines) indexed and random-accessed.
        let big = root.join("multi-mb.log");
        let mut payload = String::with_capacity(3_400_000);
        for i in 0..50_000 {
            payload.push_str(&format!(
                "2026-12-24T00:00:00Z [INFO] line={i:05} payload=abcdefghijklmnopqrstuvwxyz012345\r\n"
            ));
        }
        assert!(payload.len() > 3 * 1024 * 1024);
        std::fs::write(&big, &payload).unwrap();

        let index = LogFileIndex::build(&big).unwrap();
        assert_eq!(index.line_count(), 50_000);
        assert!(!index.has_escape());
        assert_eq!(index.file_len(), payload.len() as u64);

        let head = index.read_lines(0, 2).unwrap();
        assert!(head[0].contains("line=00000"));
        assert!(head[1].contains("line=00001"));
        assert!(!head[0].ends_with('\r'));

        let mid = index.read_lines(25_000, 3).unwrap();
        assert_eq!(mid.len(), 3);
        assert!(mid[0].contains("line=25000"));
        assert!(mid[2].contains("line=25002"));

        let tail = index.read_lines(49_998, 5).unwrap();
        assert_eq!(tail.len(), 2);
        assert!(tail[1].contains("line=49999"));

        // 2. Single huge multibyte line wraps cleanly on UTF-8 boundaries.
        let cjk = root.join("long-cjk.log");
        let long_line = "中文".repeat(2500); // 15,000 bytes, no newlines
        std::fs::write(&cjk, &long_line).unwrap();
        let cjk_index = LogFileIndex::build(&cjk).unwrap();
        assert!(cjk_index.line_count() >= 3);
        let rejoined: String = cjk_index
            .read_lines(0, cjk_index.line_count())
            .unwrap()
            .concat();
        assert_eq!(rejoined, long_line);

        // 3. Escape detection & non-.log rejection.
        let ansi = root.join("ansi.log");
        std::fs::write(&ansi, b"\x1b[31mred\x1b[0m\n").unwrap();
        assert!(LogFileIndex::build(&ansi).unwrap().has_escape());

        let bad_ext = root.join("not-a-log.txt");
        std::fs::write(&bad_ext, b"hello").unwrap();
        assert!(LogFileIndex::build(&bad_ext).is_err());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn log_file_index_does_not_emit_phantom_line_at_exact_wrap_boundary() {
        let root = std::env::temp_dir().join(format!(
            "shellune-log-exact-boundary-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // Exact 4096-byte line followed by LF, exact 4096-byte line followed by CRLF,
        // 4095-byte line followed by CRLF, and exact 2*4096-byte line followed by LF.
        let path = root.join("boundary.log");
        let mut content = String::new();
        let line_4096 = "a".repeat(MAX_INDEXED_LINE_BYTES);
        let line_4095 = "b".repeat(MAX_INDEXED_LINE_BYTES - 1);
        let line_8192 = "c".repeat(MAX_INDEXED_LINE_BYTES * 2);
        content.push_str(&line_4096);
        content.push('\n');
        content.push_str(&line_4096);
        content.push_str("\r\n");
        content.push_str(&line_4095);
        content.push_str("\r\n");
        content.push_str(&line_8192);
        content.push('\n');
        content.push_str("tail\n");
        std::fs::write(&path, &content).unwrap();

        let index = LogFileIndex::build(&path).unwrap();
        // 1 + 1 + 1 + 2 + 1 = 6 display lines, zero phantom empty lines.
        assert_eq!(index.line_count(), 6);
        let lines = index.read_lines(0, 6).unwrap();
        assert_eq!(lines[0], line_4096);
        assert_eq!(lines[1], line_4096);
        assert_eq!(lines[2], line_4095);
        assert_eq!(lines[3], "c".repeat(MAX_INDEXED_LINE_BYTES));
        assert_eq!(lines[4], "c".repeat(MAX_INDEXED_LINE_BYTES));
        assert_eq!(lines[5], "tail");

        std::fs::remove_dir_all(root).unwrap();
    }
}
