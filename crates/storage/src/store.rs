//! The file the host records live in: strict loading, atomic saving.
//!
//! Saving writes a temporary file next to the target, flushes it, and only then
//! renames it over the target. A crash, a full disk or a permission error therefore
//! leaves the previous file exactly as it was: the store never reports a save that
//! did not finish, and it never leaves a half-written host file behind.

use std::collections::HashMap;
use std::fmt;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::audit::StoreEvent;
use crate::book::{HostBook, MAX_FORMAT_VERSION};
use crate::error::{PersistError, StorageError};

/// Name of the file inside the data directory.
pub const FILE_NAME: &str = "hosts.json";

/// Name of the advisory cross-process lock file inside a storage directory.
const LOCK_FILE_NAME: &str = ".shellune.lock";

/// Maximum wait time when another writer holds a storage directory lock.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for another process to release a storage lock.
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;

#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

struct LocalLockEntry {
    state: Mutex<LocalLockState>,
    condvar: Condvar,
}

struct LocalLockState {
    owner: Option<ThreadId>,
    depth: usize,
}

fn lock_registry() -> &'static Mutex<HashMap<PathBuf, Arc<LocalLockEntry>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<LocalLockEntry>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Exclusive in-process and cross-process write lock for a storage directory.
///
/// The same thread may acquire the lock re-entrantly (for example, a multi-file
/// commit that writes hosts, groups and snapshots inside one transaction);
/// competing threads in this process and other processes wait up to a bounded
/// timeout and receive an explicit [`StorageError`] rather than deadlocking or
/// silently overwriting each other's writes.
pub struct StorageLock {
    entry: Arc<LocalLockEntry>,
    lock_path: PathBuf,
    file: Option<File>,
    owns_os_lock: bool,
}

impl fmt::Debug for StorageLock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StorageLock")
            .field("lock_path", &self.lock_path)
            .field("owns_os_lock", &self.owns_os_lock)
            .finish()
    }
}

impl StorageLock {
    /// Acquires the exclusive write lock for `root`, waiting up to the default
    /// timeout before failing explicitly.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CreateDirectory`] if `root` cannot be created or
    /// [`StorageError::Write`] if the lock cannot be acquired before timeout.
    pub fn acquire(root: &Path) -> Result<Self, StorageError> {
        Self::acquire_with_timeout(root, LOCK_TIMEOUT)
    }

    /// Acquires the exclusive write lock for `root`, waiting up to `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError::CreateDirectory`] if `root` cannot be created or
    /// [`StorageError::Write`] if the lock cannot be acquired before `timeout`.
    pub fn acquire_with_timeout(root: &Path, timeout: Duration) -> Result<Self, StorageError> {
        ensure_private_dir(root).map_err(|error| StorageError::CreateDirectory {
            path: root.to_owned(),
            reason: error.to_string(),
        })?;
        let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let lock_path = canonical.join(LOCK_FILE_NAME);
        let entry = {
            let mut registry = lock_registry()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Arc::clone(registry.entry(canonical).or_insert_with(|| {
                Arc::new(LocalLockEntry {
                    state: Mutex::new(LocalLockState {
                        owner: None,
                        depth: 0,
                    }),
                    condvar: Condvar::new(),
                })
            }))
        };

        let deadline = Instant::now() + timeout;
        let current = std::thread::current().id();
        {
            let mut state = entry
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.owner == Some(current) {
                state.depth += 1;
                return Ok(Self {
                    entry: Arc::clone(&entry),
                    lock_path,
                    file: None,
                    owns_os_lock: false,
                });
            }
            loop {
                if state.owner.is_none() {
                    state.owner = Some(current);
                    state.depth = 1;
                    break;
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(StorageError::Write {
                        path: lock_path,
                        reason:
                            "could not acquire storage lock within timeout: another writer is active"
                                .to_owned(),
                    });
                };
                let (next_state, _) = entry
                    .condvar
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next_state;
            }
        }

        // Guard ensures the in-process lock is released if acquiring the OS lock
        // fails or panics.
        let mut guard = Self {
            entry,
            lock_path: lock_path.clone(),
            file: None,
            owns_os_lock: false,
        };
        let file = acquire_os_lock(&lock_path, deadline)?;
        guard.file = Some(file);
        guard.owns_os_lock = true;
        Ok(guard)
    }
}

impl Drop for StorageLock {
    fn drop(&mut self) {
        let mut state = self
            .entry
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.depth = state.depth.saturating_sub(1);
        if state.depth == 0 {
            if self.owns_os_lock {
                #[cfg(unix)]
                let _ = std::fs::remove_file(&self.lock_path);
                if let Some(file) = self.file.take() {
                    let _ = file.unlock();
                    drop(file);
                }
                #[cfg(not(unix))]
                let _ = std::fs::remove_file(&self.lock_path);
            }
            state.owner = None;
            self.entry.condvar.notify_all();
        }
    }
}

fn acquire_os_lock(lock_path: &Path, deadline: Instant) -> Result<File, StorageError> {
    loop {
        let opened = open_lock_file(lock_path);
        let file = match opened {
            Ok(file) => file,
            Err(error)
                if cfg!(windows)
                    && error.kind() == ErrorKind::PermissionDenied
                    && Instant::now() < deadline =>
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(LOCK_RETRY_INTERVAL.min(remaining));
                continue;
            }
            Err(error) => {
                return Err(StorageError::Write {
                    path: lock_path.to_owned(),
                    reason: format!("could not open storage lock file: {error}"),
                });
            }
        };

        match file.try_lock() {
            Ok(()) => {
                if same_lock_file(lock_path, &file) {
                    return Ok(file);
                }
                // Another process unlinked the lock file before we locked its
                // inode; close this stale descriptor and retry on the path.
                let _ = file.unlock();
                drop(file);
                if Instant::now() >= deadline {
                    return Err(StorageError::Write {
                        path: lock_path.to_owned(),
                        reason:
                            "could not acquire storage lock within timeout: another process holds the lock"
                                .to_owned(),
                    });
                }
            }
            Err(TryLockError::WouldBlock) => {
                drop(file);
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(StorageError::Write {
                        path: lock_path.to_owned(),
                        reason:
                            "could not acquire storage lock within timeout: another process holds the lock"
                                .to_owned(),
                    });
                };
                std::thread::sleep(LOCK_RETRY_INTERVAL.min(remaining));
            }
            Err(TryLockError::Error(error)) => {
                return Err(StorageError::Write {
                    path: lock_path.to_owned(),
                    reason: format!("could not lock storage directory: {error}"),
                });
            }
        }
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(PRIVATE_FILE_MODE);
    }
    options.open(path)
}

#[cfg(unix)]
fn same_lock_file(path: &Path, file: &File) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(path_meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(file_meta) = file.metadata() else {
        return false;
    };
    path_meta.dev() == file_meta.dev() && path_meta.ino() == file_meta.ino()
}

#[cfg(not(unix))]
fn same_lock_file(_path: &Path, _file: &File) -> bool {
    true
}

/// Ensures `dir` exists and, on Unix, restricts its permissions to `0o700`
/// (skipping shared/system directories such as `/tmp` or `/`).
pub(crate) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    let existed = dir.exists();
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(PRIVATE_DIR_MODE);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if !existed || should_tighten_existing_dir(dir) {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
    }
    #[cfg(not(unix))]
    let _ = existed;
    Ok(())
}

#[cfg(unix)]
fn should_tighten_existing_dir(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    if dir == Path::new("/") || dir == Path::new(".") || dir == std::env::temp_dir() {
        return false;
    }
    let Ok(metadata) = std::fs::metadata(dir) else {
        return false;
    };
    // Never tighten shared sticky directories such as /tmp or /var/tmp.
    metadata.permissions().mode() & 0o1000 == 0
}

/// Creates a fresh private directory (`0o700` on Unix) without `recursive`.
pub(crate) fn create_private_dir_once(dir: &Path) -> std::io::Result<()> {
    #[allow(unused_mut)]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(PRIVATE_DIR_MODE);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
    }
    Ok(())
}

/// Tightens an already-open file to `0o600` on Unix.
pub(crate) fn tighten_file_permissions(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// Opens `path` for writing with `0o600` permissions on Unix.
pub(crate) fn open_private_file_for_write(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(PRIVATE_FILE_MODE);
    }
    let file = options.open(path)?;
    tighten_file_permissions(&file)?;
    Ok(file)
}

/// Writes `bytes` to `path` with `0o600` permissions on Unix and syncs it.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut file = open_private_file_for_write(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Where a store sends its log lines.
type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

/// A host file at a known location.
#[derive(Clone)]
pub struct HostStore {
    root: PathBuf,
    sink: Option<LogSink>,
}

impl fmt::Debug for HostStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HostStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl HostStore {
    /// A store inside the given directory.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            sink: None,
        }
    }

    /// A store at the per-user data directory of this platform.
    ///
    /// The directory is not created here: a build that never saves a host must not
    /// leave files behind, and the first save creates it.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(data_directory())
    }

    /// The same store, with every event also handed to `sink`.
    ///
    /// This is the one place a logger attaches: the store itself does not know how
    /// the lines are written, so the application can print them, keep them in a
    /// ring buffer or drop them, and the tests can capture them.
    #[must_use]
    pub fn logging_to(mut self, sink: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.sink = Some(Arc::new(sink));
        self
    }

    /// The directory the records live in.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The record file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    /// Reads the records.
    ///
    /// A missing file is not a failure: it is the first run, and it returns an
    /// empty book so an empty list is a real result rather than an error.
    ///
    /// # Errors
    ///
    /// Returns the read failure when the file exists but cannot be read, the
    /// corruption when it is not a document this build understands, and the
    /// unsupported-version failure when a newer build wrote it.
    pub fn load(&self) -> Result<HostBook, StorageError> {
        let path = self.path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // "No such file" is only a first run when the data directory is not a
            // file: a root that is a file means every path inside it is unusable,
            // and reporting an empty book there would hide the problem.
            Err(error) if error.kind() == ErrorKind::NotFound && !self.root.is_file() => {
                self.emit(&StoreEvent::Loaded { path, hosts: 0 });
                return Ok(HostBook::default());
            }
            Err(error) => {
                let error = StorageError::Read {
                    path,
                    reason: error.to_string(),
                };
                self.emit_load_failure(&error);
                return Err(error);
            }
        };

        match read_book(&path, &text) {
            Ok(book) => {
                self.emit(&StoreEvent::Loaded {
                    path,
                    hosts: book.hosts().len(),
                });
                Ok(book)
            }
            Err(error) => {
                self.emit_load_failure(&error);
                Err(error)
            }
        }
    }

    /// Writes the records atomically.
    ///
    /// # Errors
    ///
    /// Returns a directory, write or replace failure when the records could not be
    /// written, and an encode failure when they could not be serialized at all. In
    /// every case the file that was there before is untouched.
    pub fn save(&self, book: &HostBook) -> Result<(), StorageError> {
        let path = self.path();
        match self.write_atomically(book) {
            Ok(()) => {
                self.emit(&StoreEvent::Saved {
                    path,
                    hosts: book.hosts().len(),
                    connections: book.connections().len(),
                    groups: HostBook::group(book.hosts()).len(),
                    recents: book.recents().len(),
                });
                Ok(())
            }
            Err(error) => {
                self.emit(&StoreEvent::SaveFailed {
                    path,
                    reason: error.to_string(),
                });
                Err(error)
            }
        }
    }

    fn write_atomically(&self, book: &HostBook) -> Result<(), StorageError> {
        let bytes = serde_json::to_vec_pretty(book).map_err(|error| StorageError::Encode {
            reason: error.to_string(),
        })?;
        write_atomic_file(&self.root, FILE_NAME, &bytes)
    }

    fn emit(&self, event: &StoreEvent) {
        if let Some(sink) = &self.sink {
            sink(&event.line());
        }
    }

    fn emit_load_failure(&self, error: &StorageError) {
        let path = self.path();
        self.emit(&StoreEvent::LoadFailed {
            path,
            reason: error.to_string(),
        });
    }
}

/// Writes `bytes` to `name` inside `root`, atomically, under the shared
/// [`StorageLock`] and with restrictive Unix permissions (`0o700` directory,
/// `0o600` file).
///
/// Shared across storage and sync stores: every data file is user state that a
/// crash or concurrent writer must not leave half written, and every write needs
/// the same locked temporary-file-then-rename dance. A failure removes the
/// temporary file, so a rejected save does not leave a stray file beside the
/// real one.
///
/// # Errors
///
/// Returns the directory, lock, write or replace failure, keeping the previous file.
pub fn write_atomic_file(root: &Path, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    let _lock = StorageLock::acquire(root)?;
    let path = root.join(name);

    let temp = root.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        next_temp_sequence()
    ));
    let outcome = write_then_rename(&temp, &path, bytes);
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    outcome
}

/// Writes `bytes` to `name` inside a user-chosen export directory `parent`,
/// atomically and with `0o600` file permissions on Unix, WITHOUT altering
/// `parent`'s directory permissions or placing a storage lock file inside it.
///
/// Used by [`crate::ShelluneData::write_to`] so exporting a backup into a
/// shared/user directory such as `~/Documents` or `~/Desktop` never mutates
/// that directory's mode while still restricting the exported file itself.
///
/// # Errors
///
/// Returns the directory, write or replace failure, keeping any previous file.
pub(crate) fn write_atomic_export_file(
    parent: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), StorageError> {
    std::fs::create_dir_all(parent).map_err(|error| StorageError::CreateDirectory {
        path: parent.to_owned(),
        reason: error.to_string(),
    })?;
    let path = parent.join(name);
    let temp = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        next_temp_sequence()
    ));
    let outcome = write_then_rename(&temp, &path, bytes);
    if outcome.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    outcome
}

/// Writes the bytes to `temp` with private permissions, flushes them, and then
/// moves the file over `path`.
fn write_then_rename(temp: &Path, path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    {
        use std::io::Write as _;

        let mut file = open_private_file_for_write(temp).map_err(|error| StorageError::Write {
            path: path.to_owned(),
            reason: error.to_string(),
        })?;
        file.write_all(bytes)
            .and_then(|()| tighten_file_permissions(&file))
            .and_then(|()| file.sync_all())
            .map_err(|error| StorageError::Write {
                path: path.to_owned(),
                reason: error.to_string(),
            })?;
    }
    std::fs::rename(temp, path).map_err(|error| StorageError::Replace {
        path: path.to_owned(),
        reason: error.to_string(),
    })
}

/// Reads a document, refusing anything this build does not recognise.
fn read_book(path: &Path, text: &str) -> Result<HostBook, StorageError> {
    read_book_supporting(path, text, MAX_FORMAT_VERSION)
}

/// Reads a document whose version is at most `supported`.
///
/// Taking the limit as an argument is what lets a test read a file the way a build
/// that only knew format 1 reads it (R7).
pub(crate) fn read_book_supporting(
    path: &Path,
    text: &str,
    supported: u32,
) -> Result<HostBook, StorageError> {
    /// Only the version, so a newer file is named as such instead of being
    /// reported as damaged because of fields this build has never seen.
    #[derive(Deserialize)]
    struct VersionProbe {
        version: u32,
    }

    let probe: VersionProbe =
        serde_json::from_str(text).map_err(|error| StorageError::Corrupt {
            path: path.to_owned(),
            reason: error.to_string(),
        })?;
    if probe.version > supported {
        return Err(StorageError::UnsupportedVersion {
            path: path.to_owned(),
            found: probe.version,
            supported,
        });
    }
    if probe.version == 0 {
        return Err(StorageError::Corrupt {
            path: path.to_owned(),
            reason: "format version 0 was never written by Shellune".to_owned(),
        });
    }

    let book: HostBook = serde_json::from_str(text).map_err(|error| StorageError::Corrupt {
        path: path.to_owned(),
        reason: error.to_string(),
    })?;
    book.ensure_valid()
        .map_err(|reason| StorageError::Corrupt {
            path: path.to_owned(),
            reason,
        })?;
    Ok(book)
}

/// The per-user data directory of this platform.
#[must_use]
pub fn data_directory() -> PathBuf {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        })
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
    };
    let base = base.unwrap_or_else(std::env::temp_dir);
    base.join("Shellune")
}

/// A number that makes concurrent temporary-file names unique.
fn next_temp_sequence() -> u64 {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

/// Keys that mean a credential. A document that contains one is refused before
/// its values are copied into an error or a domain type.
const SECRET_KEYS: &[&str] = &[
    "password",
    "passphrase",
    "secret",
    "token",
    "credential",
    "credentials",
    "private_key",
    "privatekey",
    "private-key",
];

/// Reads a versioned JSON document, or `T::default` when the file is not there yet.
///
/// A newer `version` is reported as unsupported before the rest of the document is
/// interpreted, so fields this build has never seen are not called corruption.
/// The previous file is not rewritten. A key that names a secret is refused with
/// the key, not the value.
///
/// # Errors
///
/// Returns [`PersistError`] for a read failure, a damaged document, a secret field
/// or a newer format.
pub(crate) fn load_versioned<T>(
    root: &Path,
    file_name: &str,
    supported: u32,
    label: &'static str,
    validate: impl FnOnce(&T) -> Result<(), String>,
) -> Result<T, PersistError>
where
    T: DeserializeOwned + Default,
{
    let path = root.join(file_name);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound && !root.is_file() => {
            return Ok(T::default());
        }
        Err(error) => {
            return Err(PersistError::Read {
                label,
                path,
                reason: error.to_string(),
            });
        }
    };

    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|error| PersistError::Corrupt {
            label,
            path: path.clone(),
            reason: error.to_string(),
        })?;
    let version = match value.get("version") {
        None => {
            return Err(PersistError::Corrupt {
                label,
                path,
                reason: "the document has no format version. Leave the file unchanged and restore a copy this build wrote."
                    .to_owned(),
            });
        }
        Some(serde_json::Value::Number(number)) => number.as_u64(),
        Some(_) => None,
    };
    let Some(version) = version.and_then(|version| u32::try_from(version).ok()) else {
        return Err(PersistError::Corrupt {
            label,
            path,
            reason: "the format version is not a whole number this build can read. Leave the file unchanged."
                .to_owned(),
        });
    };
    if version > supported {
        return Err(PersistError::UnsupportedVersion {
            label,
            path,
            found: version,
            supported,
        });
    }
    if version == 0 {
        return Err(PersistError::Corrupt {
            label,
            path,
            reason: "format version 0 was never written by Shellune".to_owned(),
        });
    }
    if let Some(key) = find_secret_key(&value) {
        return Err(PersistError::Corrupt {
            label,
            path,
            reason: format!(
                "the document contains the field \"{key}\", which cannot be stored. Remove that field; its value was not kept."
            ),
        });
    }

    let parsed: T = serde_json::from_value(value).map_err(|error| PersistError::Corrupt {
        label,
        path: path.clone(),
        reason: error.to_string(),
    })?;
    validate(&parsed).map_err(|reason| PersistError::Corrupt {
        label,
        path,
        reason,
    })?;
    Ok(parsed)
}

/// Writes `bytes` as `file_name` inside `root` without leaving a partial file.
///
/// # Errors
///
/// Returns [`PersistError`] when the directory, the temporary file or the replace
/// fails. The previous file is left as it was.
pub(crate) fn save_versioned(
    root: &Path,
    file_name: &str,
    label: &'static str,
    bytes: &[u8],
) -> Result<(), PersistError> {
    write_atomic_file(root, file_name, bytes).map_err(|error| map_write_error(error, label))
}

fn map_write_error(error: StorageError, label: &'static str) -> PersistError {
    match error {
        StorageError::CreateDirectory { path, reason } => PersistError::CreateDirectory {
            label,
            path,
            reason,
        },
        StorageError::Write { path, reason } => PersistError::Write {
            label,
            path,
            reason,
        },
        StorageError::Replace { path, reason } => PersistError::Replace {
            label,
            path,
            reason,
        },
        StorageError::Encode { reason } => PersistError::Encode { label, reason },
        StorageError::Read { path, reason } | StorageError::Corrupt { path, reason } => {
            PersistError::Write {
                label,
                path,
                reason,
            }
        }
        StorageError::UnsupportedVersion {
            path,
            found,
            supported,
        } => PersistError::Write {
            label,
            path,
            reason: format!("format {found} is newer than {supported}"),
        },
    }
}

fn find_secret_key(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if is_secret_key(key) {
                    return Some(key.clone());
                }
                if let Some(found) = find_secret_key(child) {
                    return Some(found);
                }
            }
            None
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_secret_key),
        _ => None,
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEYS.contains(&lower.as_str())
}

#[cfg(test)]
mod format_tests {
    //! The host file's format versions (R7): what a format 1 file reads and writes
    //! back as, which content makes a book format 2, and what a reader that only
    //! knows format 1 makes of it.

    use super::*;
    use crate::book::FORMAT_VERSION;
    use shellune_core::{
        ConnectionRecord, CredentialId, HostConfig, LoginStep, ProxyConfig, ProxyKind, RdpConfig,
        SendText, SerialConfig, TelnetConfig, Trigger, TriggerAction,
    };

    fn scratch(name: &str) -> PathBuf {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shellune-format-{name}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    /// A host file exactly as a format 1 build writes it: an SSH host with a jump and
    /// a ProxyCommand, a desktop connection, a recent connection and a favourite.
    const FORMAT_1_BOOK: &str = r#"{
  "version": 1,
  "hosts": [
    {
      "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
      "name": "web",
      "address": "10.0.0.5",
      "port": 22,
      "user": "deploy",
      "group": null,
      "group_path": "Prod/Web",
      "jumps": [
        "7a2e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e"
      ],
      "proxy_command": "nc %h %p"
    },
    {
      "id": "7a2e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
      "name": "bastion",
      "address": "10.0.0.2",
      "port": 2222,
      "user": "ops",
      "group": "legacy"
    }
  ],
  "connections": [
    {
      "protocol": "rdp",
      "id": "8b3e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
      "name": "desk",
      "address": "10.0.0.7",
      "port": 3389,
      "user": "me"
    }
  ],
  "recents": [
    {
      "host": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
      "last_connected_unix": 1700000000,
      "connections": 2
    }
  ],
  "favorites": [
    "8b3e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e"
  ]
}"#;

    fn host(name: &str) -> HostConfig {
        HostConfig::new(name, "10.0.0.9", 22, "me").expect("host")
    }

    fn proxy() -> ProxyConfig {
        ProxyConfig::new(ProxyKind::Socks5, "proxy.corp", 1080)
            .expect("proxy")
            .with_sign_in("alice", Some(CredentialId::new()))
            .expect("user")
    }

    fn trigger() -> Trigger {
        Trigger::new("errors", "ERROR", TriggerAction::Notify).expect("trigger")
    }

    fn step() -> LoginStep {
        LoginStep::new(
            "Password:",
            SendText::VaultSecret {
                credential_id: CredentialId::new(),
            },
            10,
        )
        .expect("step")
    }

    fn saved_version(dir: &Path) -> u64 {
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).expect("written");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        value["version"].as_u64().expect("a version")
    }

    #[test]
    fn a_format_1_file_reads_and_writes_back_byte_for_byte() {
        let dir = scratch("v1-bytes");
        let store = HostStore::at(&dir);
        std::fs::write(store.path(), FORMAT_1_BOOK).expect("write");
        let book = store.load().expect("a format 1 file reads");
        assert_eq!(book.version(), FORMAT_VERSION);
        assert_eq!(book.effective_version(), FORMAT_VERSION);
        assert_eq!(book.hosts().len(), 2);
        assert_eq!(book.connections().len(), 1);
        store.save(&book).expect("saves");
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("written"),
            FORMAT_1_BOOK,
            "a book that uses nothing new keeps the exact bytes it had"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn each_format_2_field_makes_the_book_format_2_and_removing_it_returns_to_format_1() {
        type Change = fn(&mut HostBook);
        let changes: [(&str, Change); 7] = [
            ("host proxy", |book| {
                let mut web = host("web");
                web.set_proxy(Some(proxy())).expect("no ProxyCommand");
                book.insert(web).expect("inserted");
            }),
            ("host login script", |book| {
                let mut web = host("web");
                web.set_login_script(vec![step()]).expect("valid");
                book.insert(web).expect("inserted");
            }),
            ("host triggers", |book| {
                let mut web = host("web");
                web.set_triggers(vec![trigger()]).expect("valid");
                book.insert(web).expect("inserted");
            }),
            ("global triggers", |book| {
                book.set_triggers(vec![trigger()]).expect("valid");
            }),
            ("telnet record", |book| {
                let telnet = TelnetConfig::new("switch", "10.0.0.1").expect("telnet");
                book.insert_connection(ConnectionRecord::Telnet(telnet))
                    .expect("inserted");
            }),
            ("rdp proxy", |book| {
                let mut rdp = RdpConfig::new("desk", "10.0.0.7", None::<String>).expect("rdp");
                rdp.set_proxy(Some(proxy()));
                book.insert_connection(ConnectionRecord::Rdp(rdp))
                    .expect("inserted");
            }),
            ("serial trigger", |book| {
                let mut serial = SerialConfig::new("console", "COM3").expect("serial");
                serial.set_triggers(vec![trigger()]).expect("valid");
                book.insert_connection(ConnectionRecord::Serial(serial))
                    .expect("inserted");
            }),
        ];
        for (what, change) in changes {
            let dir = scratch("v2-content");
            let store = HostStore::at(&dir);
            let mut book = HostBook::new();
            book.insert(host("plain")).expect("inserted");
            store.save(&book).expect("saves");
            assert_eq!(saved_version(&dir), 1, "{what}: a plain book is format 1");

            change(&mut book);
            assert_eq!(
                book.effective_version(),
                crate::book::FORMAT_V2_VERSION,
                "{what}"
            );
            store.save(&book).expect("saves");
            assert_eq!(saved_version(&dir), 2, "{what}: written as format 2");
            let read = store.load().expect("a format 2 file reads");
            assert_eq!(read, book, "{what}: read back as saved");
            assert_eq!(read.version(), 2, "{what}");
            let text = std::fs::read_to_string(store.path()).expect("written");
            for key in ["\"password\"", "\"secret\"", "\"token\"", "\"credential\""] {
                assert!(!text.contains(key), "{what}: {key} in {text}");
            }
            let _ = std::fs::remove_dir_all(dir);
        }

        // Removing the only format 2 content writes a format 1 file again.
        let dir = scratch("v2-back");
        let store = HostStore::at(&dir);
        let mut book = HostBook::new();
        book.set_triggers(vec![trigger()]).expect("valid");
        store.save(&book).expect("saves");
        assert_eq!(saved_version(&dir), 2);
        book.set_triggers(Vec::new()).expect("valid");
        store.save(&book).expect("saves");
        assert_eq!(saved_version(&dir), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reader_that_only_knows_format_1_refuses_a_format_2_file_and_writes_nothing() {
        let dir = scratch("v1-reader");
        let store = HostStore::at(&dir);
        let mut book = HostBook::new();
        book.insert_connection(ConnectionRecord::Telnet(
            TelnetConfig::new("switch", "10.0.0.1").expect("telnet"),
        ))
        .expect("inserted");
        store.save(&book).expect("saves");
        let before = std::fs::read(store.path()).expect("written");
        let text = String::from_utf8(before.clone()).expect("utf-8");

        // The fixed `supported = 1` path is how a format 1 build reads the file.
        let error = read_book_supporting(&store.path(), &text, 1).expect_err("refused");
        assert!(
            matches!(
                error,
                StorageError::UnsupportedVersion {
                    found: 2,
                    supported: 1,
                    ..
                }
            ),
            "{error}"
        );
        assert_eq!(
            std::fs::read(store.path()).expect("still there"),
            before,
            "a refused file is left exactly as it was"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn format_3_fields_write_format_3_revert_when_cleared_and_v2_readers_refuse_untouched() {
        type Mutator = fn(&mut HostBook);
        let cases: [(&str, Mutator); 3] = [
            ("host tags", |book| {
                let mut h = host("tagged");
                h.set_tags(["prod", "web"]).expect("tags");
                book.insert(h).expect("inserted");
            }),
            ("rdp audio", |book| {
                let mut rdp = RdpConfig::new("desk", "10.0.0.7", None::<String>).expect("rdp");
                rdp.set_audio(true);
                book.insert_connection(ConnectionRecord::Rdp(rdp))
                    .expect("inserted");
            }),
            ("vnc audio", |book| {
                let mut vnc = shellune_core::VncConfig::new("kvm", "10.0.0.8").expect("vnc");
                vnc.set_audio(true);
                book.insert_connection(ConnectionRecord::Vnc(vnc))
                    .expect("inserted");
            }),
        ];
        for (what, change) in cases {
            let dir = scratch("v3-content");
            let store = HostStore::at(&dir);
            let mut book = HostBook::new();
            book.insert(host("plain")).expect("inserted");
            store.save(&book).expect("saves");
            assert_eq!(saved_version(&dir), 1, "{what}: plain starts as v1");

            change(&mut book);
            assert_eq!(book.effective_version(), MAX_FORMAT_VERSION, "{what}");
            store.save(&book).expect("saves");
            assert_eq!(saved_version(&dir), 3, "{what}: written as v3");
            let read = store.load().expect("v3 loads");
            assert_eq!(read, book, "{what}");
            assert_eq!(read.version(), 3, "{what}");

            let raw = std::fs::read_to_string(store.path()).expect("raw");
            let err = read_book_supporting(&store.path(), &raw, 2).expect_err("v2 refuses v3");
            assert!(
                matches!(
                    err,
                    StorageError::UnsupportedVersion {
                        found: 3,
                        supported: 2,
                        ..
                    }
                ),
                "{what}: {err}"
            );
            assert_eq!(std::fs::read_to_string(store.path()).expect("raw"), raw);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_file_newer_than_this_build_is_named_and_left_alone() {
        let dir = scratch("v4");
        let store = HostStore::at(&dir);
        let document = r#"{"version":4,"hosts":[],"recents":[],"something":true}"#;
        std::fs::write(store.path(), document).expect("write");
        let error = store.load().expect_err("refused");
        assert!(
            matches!(
                error,
                StorageError::UnsupportedVersion {
                    found: 4,
                    supported: MAX_FORMAT_VERSION,
                    ..
                }
            ),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(store.path()).expect("still there"),
            document
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_telnet_record_is_stored_with_its_protocol_tag_and_round_trips() {
        let mut telnet = TelnetConfig::new("switch", "10.0.0.1").expect("telnet");
        telnet.set_port(2323).expect("port");
        telnet.set_proxy(Some(proxy()));
        telnet.set_login_script(vec![step()]).expect("valid");
        let mut book = HostBook::new();
        let id = telnet.id();
        book.insert_connection(ConnectionRecord::Telnet(telnet.clone()))
            .expect("inserted");
        let text = serde_json::to_string(&book).expect("encodes");
        assert!(text.contains(r#""protocol":"telnet""#), "{text}");
        let read: HostBook = serde_json::from_str(&text).expect("decodes");
        read.ensure_valid().expect("valid");
        assert_eq!(read.connection(id), Some(ConnectionRecord::Telnet(telnet)));
        assert!(read.unreadable_connections().is_empty());
    }
}
