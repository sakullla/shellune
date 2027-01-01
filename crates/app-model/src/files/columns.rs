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

/// Default logical width of the owner column.
pub const DEFAULT_OWNER_WIDTH: f32 = 88.0;
/// Minimum logical width of the owner column.
pub const MIN_OWNER_WIDTH: f32 = 48.0;
/// Maximum logical width of the owner column.
pub const MAX_OWNER_WIDTH: f32 = 200.0;

/// Default logical width of the group column.
pub const DEFAULT_GROUP_WIDTH: f32 = 88.0;
/// Minimum logical width of the group column.
pub const MIN_GROUP_WIDTH: f32 = 48.0;
/// Maximum logical width of the group column.
pub const MAX_GROUP_WIDTH: f32 = 200.0;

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
pub enum ResizableFileColumn {
    Permissions,
    Owner,
    Group,
    Modified,
    Size,
}

/// One column whose visibility the user can turn on or off (R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileListColumn {
    Permissions,
    Owner,
    Group,
}

/// Logical pixel widths of the resizable file list columns, and which of the optional
/// metadata columns are shown, persisted locally (R4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileColumnWidths {
    pub permissions: f32,
    pub owner: f32,
    pub group: f32,
    pub modified: f32,
    pub size: f32,
    /// `None` keeps the old light default: the permissions column appears for remote
    /// listings when the column is wide enough; `Some` is the user's explicit choice.
    pub permissions_visible: Option<bool>,
    /// Whether the owner column is shown. Default off to keep the list light.
    pub owner_visible: bool,
    /// Whether the group column is shown. Default off to keep the list light.
    pub group_visible: bool,
}

impl Default for FileColumnWidths {
    fn default() -> Self {
        Self {
            permissions: DEFAULT_PERMISSIONS_WIDTH,
            owner: DEFAULT_OWNER_WIDTH,
            group: DEFAULT_GROUP_WIDTH,
            modified: DEFAULT_MODIFIED_WIDTH,
            size: DEFAULT_SIZE_WIDTH,
            permissions_visible: None,
            owner_visible: false,
            group_visible: false,
        }
    }
}

impl FileColumnWidths {
    /// Clamps all column widths to safe, readable bounds.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            permissions: clamp_finite(
                self.permissions,
                MIN_PERMISSIONS_WIDTH,
                MAX_PERMISSIONS_WIDTH,
                DEFAULT_PERMISSIONS_WIDTH,
            ),
            owner: clamp_finite(
                self.owner,
                MIN_OWNER_WIDTH,
                MAX_OWNER_WIDTH,
                DEFAULT_OWNER_WIDTH,
            ),
            group: clamp_finite(
                self.group,
                MIN_GROUP_WIDTH,
                MAX_GROUP_WIDTH,
                DEFAULT_GROUP_WIDTH,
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
            permissions_visible: self.permissions_visible,
            owner_visible: self.owner_visible,
            group_visible: self.group_visible,
        }
    }

    /// Reads the current logical width of one resizable column.
    #[must_use]
    pub const fn get(self, column: ResizableFileColumn) -> f32 {
        match column {
            ResizableFileColumn::Permissions => self.permissions,
            ResizableFileColumn::Owner => self.owner,
            ResizableFileColumn::Group => self.group,
            ResizableFileColumn::Modified => self.modified,
            ResizableFileColumn::Size => self.size,
        }
    }

    /// Sets one column's logical width, clamped to its valid range. Returns whether it changed.
    pub fn set(&mut self, column: ResizableFileColumn, width: f32) -> bool {
        let next = match column {
            ResizableFileColumn::Permissions => clamp_finite(
                width,
                MIN_PERMISSIONS_WIDTH,
                MAX_PERMISSIONS_WIDTH,
                DEFAULT_PERMISSIONS_WIDTH,
            ),
            ResizableFileColumn::Owner => {
                clamp_finite(width, MIN_OWNER_WIDTH, MAX_OWNER_WIDTH, DEFAULT_OWNER_WIDTH)
            }
            ResizableFileColumn::Group => {
                clamp_finite(width, MIN_GROUP_WIDTH, MAX_GROUP_WIDTH, DEFAULT_GROUP_WIDTH)
            }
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
            ResizableFileColumn::Owner => &mut self.owner,
            ResizableFileColumn::Group => &mut self.group,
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
    pub fn reset(&mut self, column: ResizableFileColumn) -> bool {
        let default = match column {
            ResizableFileColumn::Permissions => DEFAULT_PERMISSIONS_WIDTH,
            ResizableFileColumn::Owner => DEFAULT_OWNER_WIDTH,
            ResizableFileColumn::Group => DEFAULT_GROUP_WIDTH,
            ResizableFileColumn::Modified => DEFAULT_MODIFIED_WIDTH,
            ResizableFileColumn::Size => DEFAULT_SIZE_WIDTH,
        };
        self.set(column, default)
    }

    /// Turns one optional column's visibility round from its current effective state.
    /// Returns whether the choice changed.
    pub fn toggle_visibility(&mut self, column: FileListColumn, shown: bool) -> bool {
        match column {
            FileListColumn::Permissions => {
                let next = Some(!shown);
                if self.permissions_visible == next {
                    return false;
                }
                self.permissions_visible = next;
            }
            FileListColumn::Owner => self.owner_visible = !self.owner_visible,
            FileListColumn::Group => self.group_visible = !self.group_visible,
        }
        true
    }

    /// Loads remembered column widths from `data_root/files-columns.json`, falling back
    /// to defaults when the file is missing or unreadable.
    #[must_use]
    pub fn load_from(data_root: &Path) -> Self {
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
            owner: read_f32("owner", defaults.owner),
            group: read_f32("group", defaults.group),
            modified: read_f32("modified", defaults.modified),
            size: read_f32("size", defaults.size),
            permissions_visible: obj
                .get("permissions_visible")
                .and_then(serde_json::Value::as_bool),
            owner_visible: obj
                .get("owner_visible")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(defaults.owner_visible),
            group_visible: obj
                .get("group_visible")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(defaults.group_visible),
        }
        .clamped()
    }

    /// Atomically saves remembered column widths and visibility to `data_root/files-columns.json`.
    pub fn save_to(&self, data_root: &Path) {
        let clamped = self.clamped();
        let value = serde_json::json!({
            "permissions": clamped.permissions,
            "owner": clamped.owner,
            "group": clamped.group,
            "modified": clamped.modified,
            "size": clamped.size,
            "permissions_visible": clamped.permissions_visible,
            "owner_visible": clamped.owner_visible,
            "group_visible": clamped.group_visible,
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
