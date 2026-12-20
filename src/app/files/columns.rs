//! Draggable file list column widths with device-local persistence (R4).

use std::path::Path;

/// Device-local file name storing remembered SFTP/local file column widths.
const COLUMNS_FILE_NAME: &str = "files-columns.json";

/// Default logical width of the POSIX permissions column.
pub(crate) const DEFAULT_PERMISSIONS_WIDTH: f32 = 84.0;
/// Minimum logical width of the POSIX permissions column.
pub(crate) const MIN_PERMISSIONS_WIDTH: f32 = 56.0;
/// Maximum logical width of the POSIX permissions column.
pub(crate) const MAX_PERMISSIONS_WIDTH: f32 = 160.0;

/// Default logical width of the last-modified timestamp column.
pub(crate) const DEFAULT_MODIFIED_WIDTH: f32 = 96.0;
/// Minimum logical width of the last-modified timestamp column.
pub(crate) const MIN_MODIFIED_WIDTH: f32 = 64.0;
/// Maximum logical width of the last-modified timestamp column.
pub(crate) const MAX_MODIFIED_WIDTH: f32 = 200.0;

/// Default logical width of the file size column.
pub(crate) const DEFAULT_SIZE_WIDTH: f32 = 64.0;
/// Minimum logical width of the file size column.
pub(crate) const MIN_SIZE_WIDTH: f32 = 48.0;
/// Maximum logical width of the file size column.
pub(crate) const MAX_SIZE_WIDTH: f32 = 140.0;

/// Which fixed-width column of the file list is being resized by drag (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizableFileColumn {
    Permissions,
    Modified,
    Size,
}

/// Logical pixel widths of the resizable file list columns, persisted locally (R4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FileColumnWidths {
    pub(crate) permissions: f32,
    pub(crate) modified: f32,
    pub(crate) size: f32,
}

impl Default for FileColumnWidths {
    fn default() -> Self {
        Self {
            permissions: DEFAULT_PERMISSIONS_WIDTH,
            modified: DEFAULT_MODIFIED_WIDTH,
            size: DEFAULT_SIZE_WIDTH,
        }
    }
}

impl FileColumnWidths {
    /// Clamps all column widths to safe, readable bounds.
    #[must_use]
    pub(crate) fn clamped(self) -> Self {
        Self {
            permissions: clamp_finite(
                self.permissions,
                MIN_PERMISSIONS_WIDTH,
                MAX_PERMISSIONS_WIDTH,
                DEFAULT_PERMISSIONS_WIDTH,
            ),
            modified: clamp_finite(
                self.modified,
                MIN_MODIFIED_WIDTH,
                MAX_MODIFIED_WIDTH,
                DEFAULT_MODIFIED_WIDTH,
            ),
            size: clamp_finite(
                self.size,
                MIN_SIZE_WIDTH,
                MAX_SIZE_WIDTH,
                DEFAULT_SIZE_WIDTH,
            ),
        }
    }

    /// Reads the current logical width of one resizable column.
    #[must_use]
    pub(crate) const fn get(self, column: ResizableFileColumn) -> f32 {
        match column {
            ResizableFileColumn::Permissions => self.permissions,
            ResizableFileColumn::Modified => self.modified,
            ResizableFileColumn::Size => self.size,
        }
    }

    /// Sets one column's logical width, clamped to its valid range. Returns whether it changed.
    pub(crate) fn set(&mut self, column: ResizableFileColumn, width: f32) -> bool {
        let next = match column {
            ResizableFileColumn::Permissions => clamp_finite(
                width,
                MIN_PERMISSIONS_WIDTH,
                MAX_PERMISSIONS_WIDTH,
                DEFAULT_PERMISSIONS_WIDTH,
            ),
            ResizableFileColumn::Modified => clamp_finite(
                width,
                MIN_MODIFIED_WIDTH,
                MAX_MODIFIED_WIDTH,
                DEFAULT_MODIFIED_WIDTH,
            ),
            ResizableFileColumn::Size => {
                clamp_finite(width, MIN_SIZE_WIDTH, MAX_SIZE_WIDTH, DEFAULT_SIZE_WIDTH)
            }
        };
        let slot = match column {
            ResizableFileColumn::Permissions => &mut self.permissions,
            ResizableFileColumn::Modified => &mut self.modified,
            ResizableFileColumn::Size => &mut self.size,
        };
        if (*slot - next).abs() < 0.5 {
            return false;
        }
        *slot = next;
        true
    }

    /// Resets one column back to its default width. Returns whether it changed.
    pub(crate) fn reset(&mut self, column: ResizableFileColumn) -> bool {
        let default = match column {
            ResizableFileColumn::Permissions => DEFAULT_PERMISSIONS_WIDTH,
            ResizableFileColumn::Modified => DEFAULT_MODIFIED_WIDTH,
            ResizableFileColumn::Size => DEFAULT_SIZE_WIDTH,
        };
        self.set(column, default)
    }

    /// Loads remembered column widths from `data_root/files-columns.json`, falling back
    /// to defaults when the file is missing or unreadable.
    #[must_use]
    pub(crate) fn load_from(data_root: &Path) -> Self {
        let path = data_root.join(COLUMNS_FILE_NAME);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Self::default();
        };
        let Some(obj) = value.as_object() else {
            return Self::default();
        };
        let defaults = Self::default();
        let read_f32 = |key: &str, fallback: f32| -> f32 {
            obj.get(key)
                .and_then(serde_json::Value::as_f64)
                .map_or(fallback, |n| n as f32)
        };
        Self {
            permissions: read_f32("permissions", defaults.permissions),
            modified: read_f32("modified", defaults.modified),
            size: read_f32("size", defaults.size),
        }
        .clamped()
    }

    /// Atomically saves remembered column widths to `data_root/files-columns.json`.
    pub(crate) fn save_to(&self, data_root: &Path) {
        let clamped = self.clamped();
        let value = serde_json::json!({
            "permissions": clamped.permissions,
            "modified": clamped.modified,
            "size": clamped.size,
        });
        let Ok(bytes) = serde_json::to_vec_pretty(&value) else {
            return;
        };
        let _ = std::fs::create_dir_all(data_root);
        let path = data_root.join(COLUMNS_FILE_NAME);
        let tmp = data_root.join(format!("{COLUMNS_FILE_NAME}.tmp"));
        if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            #[cfg(not(unix))]
            {
                let backup = data_root.join(format!("{COLUMNS_FILE_NAME}.bak"));
                let had_existing = path.exists();
                if (!had_existing || std::fs::rename(&path, &backup).is_ok())
                    && std::fs::rename(&tmp, &path).is_ok()
                {
                    if had_existing {
                        let _ = std::fs::remove_file(&backup);
                    }
                    return;
                }
                if had_existing && !path.exists() {
                    let _ = std::fs::rename(&backup, &path);
                }
            }
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_widths_clamp_reset_and_roundtrip_on_disk() {
        let dir =
            std::env::temp_dir().join(format!("shellune-file-cols-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            FileColumnWidths::load_from(&dir),
            FileColumnWidths::default()
        );

        let mut widths = FileColumnWidths::default();
        assert!(widths.set(ResizableFileColumn::Permissions, 999.0));
        assert_eq!(widths.permissions, MAX_PERMISSIONS_WIDTH);
        assert!(widths.set(ResizableFileColumn::Modified, 10.0));
        assert_eq!(widths.modified, MIN_MODIFIED_WIDTH);
        assert!(widths.set(ResizableFileColumn::Size, 110.0));
        assert_eq!(widths.size, 110.0);

        widths.save_to(&dir);
        let loaded = FileColumnWidths::load_from(&dir);
        assert_eq!(loaded, widths);

        assert!(widths.reset(ResizableFileColumn::Size));
        assert_eq!(widths.size, DEFAULT_SIZE_WIDTH);

        // Corrupt file falls back cleanly to defaults.
        std::fs::write(dir.join(COLUMNS_FILE_NAME), b"{broken").expect("corrupt write");
        assert_eq!(
            FileColumnWidths::load_from(&dir),
            FileColumnWidths::default()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
