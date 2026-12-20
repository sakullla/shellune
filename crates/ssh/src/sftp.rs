//! Browsing directories over the connection the terminal already authenticated (R9).
//!
//! The file view must not ask for a password a second time and must not disturb the
//! shell, so the SFTP work runs on the session's own connection:
//!
//! * the shell loop owns the connection handle, so it is the only place that can
//!   open a channel; it answers a request by opening an SFTP subsystem channel and
//!   handing it over;
//! * the browser then runs in its own task, which owns the SFTP session and the
//!   requests, so a slow directory read never stops the terminal from reading or
//!   writing;
//! * a failure is reported as the answer to the request that caused it, with the
//!   kind of failure the user can act on. Nothing here changes the state of the
//!   terminal: an SFTP channel that could not be opened says nothing about whether
//!   the shell is still alive.
//!
//! Requests and answers are the domain values from shellune-core, which is what lets
//! the browser's state machine be tested without a server at all.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::{Config, SftpSession};
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use shellune_core::{
    BrowseFailure, BrowseRequest, BrowseResponse, DirEntry, DirectoryListing, FileKind,
    MutationAction, MutationOutcome, MutationStep, is_single_name, join_path, normalize_path,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::session::Command;
use crate::transport::Cancel;

/// Chunk size for temp-file download/upload operations (64 KiB).
const FILE_OP_CHUNK: usize = 64 * 1024;

/// Default maximum number of entries returned by [`SftpClient::list_dir`] (R7).
pub const DEFAULT_LIST_DIR_LIMIT: usize = 500;

/// Default maximum byte budget for [`SftpClient::read_text_file`] (256 KiB, R7).
pub const DEFAULT_READ_TEXT_MAX_BYTES: usize = 256 * 1024;

/// Default maximum byte budget for text/Markdown/JSON/CSV SFTP read-only previews (2 MiB, R4).
pub const DEFAULT_PREVIEW_TEXT_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Default maximum byte budget for image SFTP read-only previews (10 MiB, R4).
pub const DEFAULT_PREVIEW_IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;

/// The subsystem name a directory listing needs.
pub const SFTP_SUBSYSTEM: &str = "sftp";

/// How long one SFTP request may take before the browser gives up on it.
///
/// It also bounds the opening handshake, which is why a server that has no SFTP
/// subsystem at all answers "no SFTP" within this time: russh reports the subsystem
/// request as sent without waiting for the server's decision, so the refusal is only
/// visible as a handshake that never arrives.
pub const REQUEST_TIMEOUT_SECS: u64 = 10;

/// Why the shell loop could not hand over an SFTP channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChannelFailure {
    /// The server accepted the connection but has no SFTP subsystem.
    Unavailable {
        /// What the server or the protocol said.
        reason: String,
    },
    /// The connection could not carry the request at all.
    Lost {
        /// What the transport said.
        reason: String,
    },
}

/// Bounded directory listing returned by [`SftpClient::list_dir`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpDirListing {
    /// Resolved remote directory path.
    pub path: String,
    /// Sorted directory entries, truncated to the caller's entry cap.
    pub entries: Vec<DirEntry>,
    /// Total number of entries found in the directory before applying the cap.
    pub total_entries: usize,
    /// Whether entries were omitted to stay within the cap.
    pub truncated: bool,
}

/// Bounded UTF-8 text file content returned by [`SftpClient::read_text_file`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpTextRead {
    /// Remote file path read.
    pub path: String,
    /// Valid UTF-8 text content read from the remote file.
    pub content: String,
    /// Number of UTF-8 bytes returned in [`Self::content`].
    pub bytes_read: usize,
    /// Total file size in bytes reported by the server (or at least [`Self::bytes_read`]).
    pub total_bytes: u64,
    /// Whether the file was larger than the requested byte limit.
    pub truncated: bool,
}

/// Bounded raw file content returned by [`SftpClient::read_bytes_bounded`] (R4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpBytesRead {
    /// Remote file path read.
    pub path: String,
    /// Raw file bytes read (always `<= max_bytes`).
    pub bytes: Vec<u8>,
    /// Total file size reported by the server (or at least `bytes.len()`).
    pub total_bytes: u64,
    /// Remote metadata snapshot observed for the resolved regular file target.
    pub meta: RemoteFileMeta,
}

/// Outcome of writing UTF-8 text to a remote file via [`SftpClient::write_text_file`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpWriteResult {
    /// Remote file path written.
    pub path: String,
    /// Number of UTF-8 bytes written.
    pub bytes_written: u64,
    /// Whether a file already existed at [`Self::path`] before the write.
    pub existed_before: bool,
    /// Refreshed remote metadata after writing, when reported by the server.
    pub meta: Option<RemoteFileMeta>,
}

/// Outcome of uploading or downloading one file via [`SftpClient`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpTransferResult {
    /// Local filesystem path.
    pub local_path: PathBuf,
    /// Remote SFTP path.
    pub remote_path: String,
    /// Total bytes transferred.
    pub bytes_transferred: u64,
    /// Remote metadata snapshot associated with the transfer, when available.
    pub remote_meta: Option<RemoteFileMeta>,
}

/// Outcome of deleting one remote path via [`SftpClient::delete_path`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpDeleteResult {
    /// Target remote path that was deleted.
    pub path: String,
    /// Detected entry kind of the target path before deletion.
    pub kind: FileKind,
    /// Remote paths removed, leaves before parent directories.
    pub removed_paths: Vec<String>,
    /// Detailed per-path mutation outcome.
    pub outcome: MutationOutcome,
}

/// Outcome of renaming or moving one remote path via [`SftpClient::rename_path`] (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SftpRenameResult {
    /// Original remote path.
    pub from: String,
    /// New remote path.
    pub to: String,
}

/// Independent async SFTP client multiplexed over an existing [`crate::SharedSshTransport`] (R7).
///
/// Opens its own SFTP subsystem channel through [`Command::Sftp`] without touching Vault
/// credentials or disturbing the file-browser UI's [`FileLink`] state.
pub struct SftpClient {
    session: SftpSession,
}

impl SftpClient {
    /// Opens a fresh multiplexed SFTP session on the connection behind `commands`.
    pub(crate) async fn open(commands: &UnboundedSender<Command>) -> Result<Self, BrowseFailure> {
        let session = open_raw_session(commands).await?;
        Ok(Self { session })
    }

    /// Borrows the underlying `russh-sftp` session.
    #[must_use]
    pub fn session(&self) -> &SftpSession {
        &self.session
    }

    /// Consumes this helper and returns the underlying `russh-sftp` session.
    #[must_use]
    pub fn into_session(self) -> SftpSession {
        self.session
    }

    /// Resolves a remote path to its canonical form on the server.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] describing why the server rejected or lost the request.
    pub async fn canonicalize(&self, path: &str) -> Result<String, BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        canonicalize(&self.session, path).await
    }

    /// Fetches metadata for one remote path, following symlinks.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] if the path does not exist, is inaccessible, or the link drops.
    pub async fn metadata(&self, path: &str) -> Result<RemoteFileMeta, BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        let meta = self
            .session
            .metadata(path)
            .await
            .map_err(|error| describe(&error, path))?;
        Ok(meta_from_sftp(&meta))
    }

    /// Lists entries in `path`, deterministically sorted and capped at `max_entries`.
    ///
    /// An empty path resolves the server's login directory via SFTP `canonicalize(".")`, and any
    /// non-absolute path is resolved on the server via SFTP `canonicalize(path)` before listing.
    /// Symlink entries have their targets resolved via SFTP `read_link`.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::NotADirectory`] when `path` is a regular file, or another
    /// [`BrowseFailure`] variant on permission, missing-path, or transport errors.
    pub async fn list_dir(
        &self,
        path: &str,
        max_entries: usize,
    ) -> Result<SftpDirListing, BrowseFailure> {
        self.list_dir_inner(path, max_entries, true).await
    }

    /// Lists entries in `path`, deterministically sorted and capped at `max_entries`,
    /// without issuing any per-entry `read_link` RPCs for symbolic links (R5).
    ///
    /// Suitable for latency-sensitive callers such as asynchronous terminal path
    /// completion where probing symlink targets one by one is explicitly forbidden.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::NotADirectory`] when `path` is a regular file, or another
    /// [`BrowseFailure`] variant on permission, missing-path, or transport errors.
    pub async fn list_dir_without_symlinks(
        &self,
        path: &str,
        max_entries: usize,
    ) -> Result<SftpDirListing, BrowseFailure> {
        self.list_dir_inner(path, max_entries, false).await
    }

    async fn list_dir_inner(
        &self,
        path: &str,
        max_entries: usize,
        resolve_symlinks: bool,
    ) -> Result<SftpDirListing, BrowseFailure> {
        let resolved = if path.trim().is_empty() {
            canonicalize(&self.session, ".").await?
        } else if !path.starts_with('/') {
            canonicalize(&self.session, path).await?
        } else {
            path.to_owned()
        };
        let raw_entries: Vec<DirEntry> = match self.session.read_dir(&resolved).await {
            Ok(read_dir) => read_dir
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let metadata = entry.metadata();
                    let kind = kind_of(&metadata);
                    let size = match kind {
                        FileKind::Directory => None,
                        _ => metadata.size,
                    };
                    DirEntry::new(name, kind, size).map(|item| {
                        item.with_modified(metadata.mtime.map(u64::from))
                            .with_permissions(metadata.permissions)
                    })
                })
                .collect(),
            Err(error) => {
                let failure = describe(&error, &resolved);
                if matches!(
                    failure,
                    BrowseFailure::Refused { .. } | BrowseFailure::NotFound { .. }
                ) && let Ok(metadata) = self.session.metadata(&resolved).await
                    && !metadata.is_dir()
                {
                    return Err(BrowseFailure::NotADirectory { path: resolved });
                }
                return Err(failure);
            }
        };
        let listing = DirectoryListing::new(&resolved, raw_entries);
        let normalized_path = listing.path().to_owned();
        let total_entries = listing.entries().len();
        let truncated = total_entries > max_entries;
        let mut entries: Vec<DirEntry> = listing
            .entries()
            .iter()
            .take(max_entries)
            .cloned()
            .collect();
        if resolve_symlinks {
            for entry in &mut entries {
                if entry.kind() == FileKind::Symlink {
                    let full = join_path(&normalized_path, entry.name());
                    if let Ok(target) = self.session.read_link(&full).await {
                        *entry = entry.clone().with_link_target(Some(target));
                    }
                }
            }
        }
        Ok(SftpDirListing {
            path: normalized_path,
            entries,
            total_entries,
            truncated,
        })
    }

    /// Reads at most `max_bytes` of a remote UTF-8 text file, rejecting binary content.
    ///
    /// Rejects directories, files containing NUL (`0x00`) bytes, and invalid UTF-8 sequences.
    /// When a valid UTF-8 file is truncated mid-character at `max_bytes`, the incomplete
    /// trailing UTF-8 sequence is trimmed cleanly instead of failing.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::Refused`] for directories or binary/non-UTF-8 files, or another
    /// [`BrowseFailure`] on missing-path, permission, or connection errors.
    pub async fn read_text_file(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<SftpTextRead, BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        let metadata = self
            .session
            .metadata(path)
            .await
            .map_err(|error| describe(&error, path))?;
        if metadata.is_dir() {
            return Err(BrowseFailure::Refused {
                reason: format!("{path} is a directory"),
            });
        }
        let mut remote = self
            .session
            .open(path)
            .await
            .map_err(|error| describe(&error, path))?;
        let read_cap = max_bytes.saturating_add(1);
        let mut raw = Vec::with_capacity(read_cap.min(FILE_OP_CHUNK));
        let mut chunk = vec![0u8; FILE_OP_CHUNK.min(read_cap.max(1))];
        while raw.len() < read_cap {
            let remaining = read_cap - raw.len();
            let to_read = remaining.min(chunk.len());
            let read = remote.read(&mut chunk[..to_read]).await.map_err(|error| {
                BrowseFailure::ConnectionLost {
                    reason: error.to_string(),
                }
            })?;
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..read]);
        }
        let truncated = raw.len() > max_bytes;
        let slice = &raw[..raw.len().min(max_bytes)];
        let content = decode_bounded_utf8(path, slice, truncated)?;
        let bytes_read = content.len();
        let reported_size = metadata.size.unwrap_or(raw.len() as u64);
        let total_bytes = reported_size.max(raw.len() as u64);
        Ok(SftpTextRead {
            path: path.to_owned(),
            content,
            bytes_read,
            total_bytes,
            truncated,
        })
    }

    /// Reads up to `max_bytes` raw bytes from a remote regular file for image/binary preview (R4).
    ///
    /// Inspects `symlink_metadata` and target `metadata` so symlinks to regular files are
    /// followed safely while directories, broken symlinks, and special files (FIFOs/devices)
    /// are rejected. Files larger than `max_bytes` are refused before downloading.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::Refused`] if the file is not a regular file or exceeds
    /// `max_bytes`, or another [`BrowseFailure`] on missing-path, permission, or transport errors.
    pub async fn read_bytes_bounded(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<SftpBytesRead, BrowseFailure> {
        self.read_bytes_bounded_inner(path, max_bytes, None).await
    }

    /// Reads up to `max_bytes` raw bytes from a remote regular file with cooperative
    /// cancellation (R4).
    ///
    /// Firing `cancel` aborts the read promptly without waiting for the remaining bytes.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::Refused`] when cancelled, oversized, or not a regular file,
    /// or another [`BrowseFailure`] on SFTP/transport failure.
    pub async fn read_bytes_bounded_cancellable(
        &self,
        path: &str,
        max_bytes: usize,
        cancel: &Cancel,
    ) -> Result<SftpBytesRead, BrowseFailure> {
        self.read_bytes_bounded_inner(path, max_bytes, Some(cancel))
            .await
    }

    async fn read_bytes_bounded_inner(
        &self,
        path: &str,
        max_bytes: usize,
        cancel: Option<&Cancel>,
    ) -> Result<SftpBytesRead, BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        if cancel.is_some_and(Cancel::is_cancelled) {
            return Err(BrowseFailure::Refused {
                reason: "preview cancelled".to_owned(),
            });
        }
        let (metadata, _is_symlink) = inspect_regular_file_target(&self.session, path).await?;
        let meta = meta_from_sftp(&metadata);
        if meta.size > max_bytes as u64 {
            return Err(BrowseFailure::Refused {
                reason: format!(
                    "{path} ({} bytes) exceeds the preview limit of {max_bytes} bytes",
                    meta.size
                ),
            });
        }
        if cancel.is_some_and(Cancel::is_cancelled) {
            return Err(BrowseFailure::Refused {
                reason: "preview cancelled".to_owned(),
            });
        }
        let mut remote = self
            .session
            .open(path)
            .await
            .map_err(|error| describe(&error, path))?;
        let mut bytes = Vec::with_capacity((meta.size as usize).min(max_bytes).min(FILE_OP_CHUNK));
        let mut chunk = vec![0u8; FILE_OP_CHUNK];
        loop {
            let read_result = tokio::select! {
                biased;
                () = async {
                    if let Some(cancel) = cancel {
                        cancel.cancelled().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    return Err(BrowseFailure::Refused {
                        reason: "preview cancelled".to_owned(),
                    });
                }
                res = remote.read(&mut chunk) => res,
            };
            let read = read_result.map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
            if read == 0 {
                break;
            }
            if bytes.len().saturating_add(read) > max_bytes {
                return Err(BrowseFailure::Refused {
                    reason: format!(
                        "{path} exceeded the preview limit of {max_bytes} bytes while reading"
                    ),
                });
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        let total_bytes = meta.size.max(bytes.len() as u64);
        Ok(SftpBytesRead {
            path: path.to_owned(),
            bytes,
            total_bytes,
            meta,
        })
    }

    /// Writes UTF-8 text to `path`, creating or truncating the remote file.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::Refused`] if `path` is a directory, or another [`BrowseFailure`]
    /// on permission, missing-parent, or transport errors.
    pub async fn write_text_file(
        &self,
        path: &str,
        content: &str,
    ) -> Result<SftpWriteResult, BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        let existed_before = match self.session.metadata(path).await {
            Ok(metadata) => {
                if metadata.is_dir() {
                    return Err(BrowseFailure::Refused {
                        reason: format!("{path} is a directory"),
                    });
                }
                true
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => false,
            Err(error) => return Err(describe(&error, path)),
        };
        let mut remote = self
            .session
            .open_with_flags(
                path,
                OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
            )
            .await
            .map_err(|error| describe(&error, path))?;
        let bytes = content.as_bytes();
        for piece in bytes.chunks(FILE_OP_CHUNK) {
            remote
                .write_all(piece)
                .await
                .map_err(|error| BrowseFailure::ConnectionLost {
                    reason: error.to_string(),
                })?;
        }
        remote
            .flush()
            .await
            .map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
        let _ = remote.shutdown().await;
        drop(remote);

        let meta = self
            .session
            .metadata(path)
            .await
            .ok()
            .map(|m| meta_from_sftp(&m));
        Ok(SftpWriteResult {
            path: path.to_owned(),
            bytes_written: bytes.len() as u64,
            existed_before,
            meta,
        })
    }

    /// Uploads a local file to `remote_path` over this SFTP channel.
    ///
    /// When `overwrite` is `false` and `remote_path` already exists, returns
    /// [`BrowseFailure::AlreadyExists`] without modifying the remote file.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] on missing/invalid local or remote paths, overwrite refusal,
    /// permission errors, or transport failure.
    pub async fn upload_file(
        &self,
        local_path: &Path,
        remote_path: &str,
        overwrite: bool,
    ) -> Result<SftpTransferResult, BrowseFailure> {
        validate_non_empty_path(remote_path, "remote path")?;
        let local_meta = tokio::fs::metadata(local_path)
            .await
            .map_err(|error| local_io_failure(&error, local_path))?;
        if local_meta.is_dir() {
            return Err(BrowseFailure::Refused {
                reason: format!("{} is a directory", local_path.display()),
            });
        }
        match self.session.metadata(remote_path).await {
            Ok(meta) => {
                if meta.is_dir() {
                    return Err(BrowseFailure::Refused {
                        reason: format!("{remote_path} is a directory"),
                    });
                }
                if !overwrite {
                    return Err(BrowseFailure::AlreadyExists {
                        path: remote_path.to_owned(),
                    });
                }
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {}
            Err(error) => return Err(describe(&error, remote_path)),
        }
        let mut local = tokio::fs::File::open(local_path)
            .await
            .map_err(|error| local_io_failure(&error, local_path))?;
        let flags = if overwrite {
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE
        } else {
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE
        };
        let mut remote = self
            .session
            .open_with_flags(remote_path, flags)
            .await
            .map_err(|error| describe(&error, remote_path))?;
        let mut buf = vec![0u8; FILE_OP_CHUNK];
        let mut bytes_transferred: u64 = 0;
        loop {
            let read = local
                .read(&mut buf)
                .await
                .map_err(|error| local_io_failure(&error, local_path))?;
            if read == 0 {
                break;
            }
            remote.write_all(&buf[..read]).await.map_err(|error| {
                BrowseFailure::ConnectionLost {
                    reason: error.to_string(),
                }
            })?;
            bytes_transferred = bytes_transferred.saturating_add(read as u64);
        }
        remote
            .flush()
            .await
            .map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
        let _ = remote.shutdown().await;
        drop(remote);

        let remote_meta = self
            .session
            .metadata(remote_path)
            .await
            .ok()
            .map(|m| meta_from_sftp(&m));
        Ok(SftpTransferResult {
            local_path: local_path.to_path_buf(),
            remote_path: remote_path.to_owned(),
            bytes_transferred,
            remote_meta,
        })
    }

    /// Downloads `remote_path` to `local_path` over this SFTP channel.
    ///
    /// Creates missing parent directories locally. When `overwrite` is `false` and `local_path`
    /// already exists, returns [`BrowseFailure::AlreadyExists`] without modifying the local file.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] on remote or local path errors, overwrite refusal, or
    /// transport failure.
    pub async fn download_file(
        &self,
        remote_path: &str,
        local_path: &Path,
        overwrite: bool,
    ) -> Result<SftpTransferResult, BrowseFailure> {
        validate_non_empty_path(remote_path, "remote path")?;
        let remote_metadata = self
            .session
            .metadata(remote_path)
            .await
            .map_err(|error| describe(&error, remote_path))?;
        if remote_metadata.is_dir() {
            return Err(BrowseFailure::Refused {
                reason: format!("{remote_path} is a directory"),
            });
        }
        if let Ok(local_meta) = tokio::fs::metadata(local_path).await {
            if local_meta.is_dir() {
                return Err(BrowseFailure::Refused {
                    reason: format!("{} is a directory", local_path.display()),
                });
            }
            if !overwrite {
                return Err(BrowseFailure::AlreadyExists {
                    path: local_path.to_string_lossy().into_owned(),
                });
            }
        }
        if let Some(parent) = local_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| local_io_failure(&error, parent))?;
        }
        let mut remote = self
            .session
            .open(remote_path)
            .await
            .map_err(|error| describe(&error, remote_path))?;
        let mut open_opts = tokio::fs::OpenOptions::new();
        open_opts.write(true);
        if overwrite {
            open_opts.create(true).truncate(true);
        } else {
            open_opts.create_new(true);
        }
        let mut local = open_opts
            .open(local_path)
            .await
            .map_err(|error| local_io_failure(&error, local_path))?;
        let mut buf = vec![0u8; FILE_OP_CHUNK];
        let mut bytes_transferred: u64 = 0;
        loop {
            let read =
                remote
                    .read(&mut buf)
                    .await
                    .map_err(|error| BrowseFailure::ConnectionLost {
                        reason: error.to_string(),
                    })?;
            if read == 0 {
                break;
            }
            local
                .write_all(&buf[..read])
                .await
                .map_err(|error| local_io_failure(&error, local_path))?;
            bytes_transferred = bytes_transferred.saturating_add(read as u64);
        }
        local
            .flush()
            .await
            .map_err(|error| local_io_failure(&error, local_path))?;
        Ok(SftpTransferResult {
            local_path: local_path.to_path_buf(),
            remote_path: remote_path.to_owned(),
            bytes_transferred,
            remote_meta: Some(meta_from_sftp(&remote_metadata)),
        })
    }

    /// Deletes a remote file, symlink, or directory.
    ///
    /// Symlinks are inspected via `symlink_metadata` so the link itself is removed rather than
    /// traversing into its target. When `path` is a directory and `recursive` is `false`, only
    /// an empty directory can be removed; when `recursive` is `true`, entries are removed
    /// bottom-up. Refuses `"/"` unconditionally.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] if the path is invalid, missing, refused, or not completely
    /// deleted.
    pub async fn delete_path(
        &self,
        path: &str,
        recursive: bool,
    ) -> Result<SftpDeleteResult, BrowseFailure> {
        validate_deletable_path(path)?;
        let metadata = self
            .session
            .symlink_metadata(path)
            .await
            .map_err(|error| describe(&error, path))?;
        let kind = kind_of(&metadata);
        let action = MutationAction::Delete {
            path: path.to_owned(),
            kind,
        };
        if kind.is_directory() {
            let canonical = canonicalize(&self.session, path).await?;
            if normalize_path(&canonical) == "/" {
                return Err(BrowseFailure::Refused {
                    reason: "refusing to delete root directory '/'".to_owned(),
                });
            }
            if recursive {
                let outcome = delete(&self.session, path.to_owned(), kind).await;
                if !outcome.succeeded() {
                    return Err(outcome.first_failure().cloned().unwrap_or_else(|| {
                        BrowseFailure::Refused {
                            reason: format!("failed to delete directory {path}"),
                        }
                    }));
                }
                let removed_paths = outcome
                    .steps()
                    .iter()
                    .filter(|step| step.is_done())
                    .map(|step| step.path().to_owned())
                    .collect();
                return Ok(SftpDeleteResult {
                    path: path.to_owned(),
                    kind,
                    removed_paths,
                    outcome,
                });
            }
            self.session
                .remove_dir(path)
                .await
                .map_err(|error| describe(&error, path))?;
            let outcome = MutationOutcome::new(
                action,
                vec![MutationStep::done(path.to_owned(), Some(kind))],
            );
            return Ok(SftpDeleteResult {
                path: path.to_owned(),
                kind,
                removed_paths: vec![path.to_owned()],
                outcome,
            });
        }
        self.session
            .remove_file(path)
            .await
            .map_err(|error| describe(&error, path))?;
        let outcome = MutationOutcome::new(
            action,
            vec![MutationStep::done(path.to_owned(), Some(kind))],
        );
        Ok(SftpDeleteResult {
            path: path.to_owned(),
            kind,
            removed_paths: vec![path.to_owned()],
            outcome,
        })
    }

    /// Renames or moves `from` to `to` on the remote host.
    ///
    /// When `overwrite` is `false` and `to` already exists, returns
    /// [`BrowseFailure::AlreadyExists`]. When `overwrite` is `true` and the server rejects
    /// SFTP v3 rename onto an existing non-directory destination, removes the destination file
    /// and retries once; existing directories are never silently replaced.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] if `from` does not exist, `to` collides when `!overwrite`, or
    /// the server refuses the rename.
    pub async fn rename_path(
        &self,
        from: &str,
        to: &str,
        overwrite: bool,
    ) -> Result<SftpRenameResult, BrowseFailure> {
        validate_non_empty_path(from, "source path")?;
        validate_non_empty_path(to, "destination path")?;
        let from_meta = self
            .session
            .symlink_metadata(from)
            .await
            .map_err(|error| describe(&error, from))?;
        if from == to
            || self
                .is_same_remote_entry(from, to, from_meta.is_dir())
                .await?
        {
            return Ok(SftpRenameResult {
                from: from.to_owned(),
                to: to.to_owned(),
            });
        }
        if !overwrite {
            match self.session.try_exists(to).await {
                Ok(true) => {
                    return Err(BrowseFailure::AlreadyExists {
                        path: to.to_owned(),
                    });
                }
                Ok(false) => {}
                Err(error) => return Err(describe(&error, to)),
            }
        }
        match self.session.rename(from, to).await {
            Ok(()) => Ok(SftpRenameResult {
                from: from.to_owned(),
                to: to.to_owned(),
            }),
            Err(error) if overwrite => {
                if let Ok(dest_meta) = self.session.symlink_metadata(to).await
                    && !dest_meta.is_dir()
                {
                    self.session
                        .remove_file(to)
                        .await
                        .map_err(|remove_err| describe(&remove_err, to))?;
                    self.session
                        .rename(from, to)
                        .await
                        .map_err(|retry_err| describe(&retry_err, to))?;
                    return Ok(SftpRenameResult {
                        from: from.to_owned(),
                        to: to.to_owned(),
                    });
                }
                Err(describe(&error, to))
            }
            Err(error) => Err(describe(&error, to)),
        }
    }

    /// Cleanly closes this SFTP subsystem channel without disturbing the SSH transport.
    ///
    /// # Errors
    ///
    /// Returns a [`BrowseFailure`] if closing the SFTP channel fails.
    pub async fn close(self) -> Result<(), BrowseFailure> {
        self.session
            .close()
            .await
            .map_err(|error| describe(&error, ""))
    }

    async fn is_same_remote_entry(
        &self,
        from: &str,
        to: &str,
        from_is_dir: bool,
    ) -> Result<bool, BrowseFailure> {
        let Some((from_parent, from_leaf)) = split_parent_and_leaf(from, from_is_dir) else {
            return Ok(false);
        };
        let Some((to_parent, to_leaf)) = split_parent_and_leaf(to, from_is_dir) else {
            return Ok(false);
        };
        if from_leaf != to_leaf {
            return Ok(false);
        }
        if from_parent.starts_with('/') && to_parent.starts_with('/') && from_parent == to_parent {
            return Ok(true);
        }
        let from_canonical_parent = canonicalize(&self.session, from_parent).await?;
        let to_canonical_parent = match canonicalize(&self.session, to_parent).await {
            Ok(parent) => parent,
            Err(BrowseFailure::NotFound { .. }) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(normalize_path(&from_canonical_parent) == normalize_path(&to_canonical_parent))
    }
}

fn split_parent_and_leaf(path: &str, allow_trailing_slash: bool) -> Option<(&str, &str)> {
    if !allow_trailing_slash && path.ends_with('/') {
        return None;
    }
    let stripped = path.trim_end_matches('/');
    if stripped.is_empty() {
        return None;
    }
    match stripped.rfind('/') {
        Some(idx) => {
            let leaf = &stripped[idx + 1..];
            if leaf.is_empty() || leaf == "." || leaf == ".." {
                return None;
            }
            let raw_parent = &stripped[..idx];
            let parent = if raw_parent.is_empty() || raw_parent.bytes().all(|byte| byte == b'/') {
                "/"
            } else {
                raw_parent
            };
            Some((parent, leaf))
        }
        None => {
            if stripped == "." || stripped == ".." {
                return None;
            }
            Some((".", stripped))
        }
    }
}

fn validate_non_empty_path(path: &str, label: &str) -> Result<(), BrowseFailure> {
    if path.trim().is_empty() {
        return Err(BrowseFailure::Refused {
            reason: format!("{label} must not be empty"),
        });
    }
    Ok(())
}

fn is_root_or_dot_component_target(path: &str) -> bool {
    let stripped = path.trim_end_matches('/');
    if stripped.is_empty() {
        return true;
    }
    matches!(stripped.rsplit('/').next(), Some("." | ".."))
}

fn validate_deletable_path(path: &str) -> Result<(), BrowseFailure> {
    validate_non_empty_path(path, "remote path")?;
    let trimmed = path.trim();
    if is_root_or_dot_component_target(path) || is_root_or_dot_component_target(trimmed) {
        return Err(BrowseFailure::Refused {
            reason: format!("refusing to delete protected directory path '{path}'"),
        });
    }
    if (path.starts_with('/') && normalize_path(path) == "/")
        || (trimmed.starts_with('/') && normalize_path(trimmed) == "/")
    {
        return Err(BrowseFailure::Refused {
            reason: "refusing to delete root directory '/'".to_owned(),
        });
    }
    Ok(())
}

/// Validates and decodes bounded bytes as UTF-8 text while rejecting binary content.
fn decode_bounded_utf8(path: &str, bytes: &[u8], truncated: bool) -> Result<String, BrowseFailure> {
    if bytes.contains(&0) {
        return Err(BrowseFailure::Refused {
            reason: format!("{path} appears to be a binary file (contains NUL bytes)"),
        });
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(error) if truncated && error.error_len().is_none() => {
            let valid = &bytes[..error.valid_up_to()];
            let text = std::str::from_utf8(valid).map_err(|_| BrowseFailure::Refused {
                reason: format!("{path} is not valid UTF-8 text"),
            })?;
            Ok(text.to_owned())
        }
        Err(_) => Err(BrowseFailure::Refused {
            reason: format!("{path} is not valid UTF-8 text"),
        }),
    }
}

fn local_io_failure(error: &std::io::Error, path: &Path) -> BrowseFailure {
    let display = path.to_string_lossy().into_owned();
    match error.kind() {
        std::io::ErrorKind::NotFound => BrowseFailure::NotFound { path: display },
        std::io::ErrorKind::PermissionDenied => BrowseFailure::PermissionDenied { path: display },
        std::io::ErrorKind::AlreadyExists => BrowseFailure::AlreadyExists { path: display },
        _ => BrowseFailure::Refused {
            reason: format!("{display}: {error}"),
        },
    }
}

/// Snapshot of a remote file's size, mtime, and permissions used for conflict checks (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFileMeta {
    /// File size in bytes.
    pub size: u64,
    /// Last-modified time in Unix seconds, when reported by the server.
    pub modified_unix: Option<u64>,
    /// POSIX permission bits (`mode & 0o7777`), when reported by the server.
    pub permissions: Option<u32>,
}

/// Returns `true` when the remote file's size or mtime differs from the snapshot
/// taken before editing (R9).
#[must_use]
pub fn remote_file_changed(expected: &RemoteFileMeta, actual: &RemoteFileMeta) -> bool {
    expected.size != actual.size || expected.modified_unix != actual.modified_unix
}

/// High-level SFTP file creation and external-edit temp-file operations (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOpRequest {
    /// Creates a new empty regular file inside `directory` without clobbering existing entries.
    CreateEmptyFile {
        /// Request identifier echoed in the response.
        request: u64,
        /// Remote parent directory.
        directory: String,
        /// Single file name (must not contain path separators).
        name: String,
    },
    /// Downloads a remote file to a controlled local temp path and captures its metadata snapshot.
    DownloadToTemp {
        /// Request identifier echoed in the response.
        request: u64,
        /// Remote file path to read.
        remote_path: String,
        /// Local temp file destination path.
        local_temp_path: PathBuf,
        /// Optional maximum byte limit (e.g. for preview/external edit safety).
        max_bytes: Option<u64>,
    },
    /// Uploads an edited local temp file back to `remote_path`, guarding against concurrent
    /// remote edits via `(size, modified_unix)` comparison unless `force` is `true`.
    UploadFromTemp {
        /// Request identifier echoed in the response.
        request: u64,
        /// Local edited temp file path.
        local_temp_path: PathBuf,
        /// Remote destination path.
        remote_path: String,
        /// Snapshot recorded when the file was downloaded.
        expected: RemoteFileMeta,
        /// When `true`, bypasses the mtime/size conflict check after user confirmation.
        force: bool,
    },
}

impl FileOpRequest {
    /// Request identifier echoed by the matching [`FileOpResponse`].
    #[must_use]
    pub const fn request(&self) -> u64 {
        match self {
            Self::CreateEmptyFile { request, .. }
            | Self::DownloadToTemp { request, .. }
            | Self::UploadFromTemp { request, .. } => *request,
        }
    }
}

/// Answer to one [`FileOpRequest`] (R9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOpResponse {
    /// A new empty file was created at `path`.
    EmptyFileCreated {
        /// Request identifier.
        request: u64,
        /// Full remote path of the created file.
        path: String,
    },
    /// The remote file was downloaded to `local_temp_path` with snapshot `meta`.
    DownloadedToTemp {
        /// Request identifier.
        request: u64,
        /// Remote path that was downloaded.
        remote_path: String,
        /// Local temp path written.
        local_temp_path: PathBuf,
        /// Remote metadata snapshot for conflict checking on upload-back.
        meta: RemoteFileMeta,
    },
    /// The edited temp file was uploaded back to `remote_path`; `meta` is the refreshed snapshot.
    UploadedFromTemp {
        /// Request identifier.
        request: u64,
        /// Remote path updated.
        remote_path: String,
        /// Refreshed remote metadata after upload.
        meta: RemoteFileMeta,
    },
    /// Upload-back was aborted because the remote file changed since download.
    Conflict {
        /// Request identifier.
        request: u64,
        /// Remote path that changed.
        remote_path: String,
        /// Metadata snapshot recorded when editing began.
        expected: RemoteFileMeta,
        /// Current remote metadata observed before upload.
        actual: RemoteFileMeta,
    },
    /// The operation failed without completing.
    Failed {
        /// Request identifier.
        request: u64,
        /// Why the operation failed.
        failure: BrowseFailure,
    },
}

/// Shared cancellation registry for queued or in-flight [`FileOpRequest`]s (R4).
#[derive(Default)]
struct OpCancelRegistry {
    cancelled: Mutex<HashSet<u64>>,
    notify: Notify,
}

impl OpCancelRegistry {
    fn cancel(&self, request: u64) {
        if let Ok(mut guard) = self.cancelled.lock() {
            guard.insert(request);
        }
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self, request: u64) -> bool {
        self.cancelled
            .lock()
            .is_ok_and(|guard| guard.contains(&request))
    }

    fn finish(&self, request: u64) {
        if let Ok(mut guard) = self.cancelled.lock() {
            guard.remove(&request);
        }
    }

    async fn cancelled(&self, request: u64) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        loop {
            notified.as_mut().enable();
            if self.is_cancelled(request) {
                return;
            }
            notified.as_mut().await;
            if self.is_cancelled(request) {
                return;
            }
            notified.set(self.notify.notified());
        }
    }
}

/// The connection thread's side of the file browser and SFTP file operations.
///
/// The session builds it before the connection exists, so the browser's channels are
/// in place whether or not a connection ever needs them.
pub(crate) struct Wiring {
    /// Requests the browser made.
    pub requests: UnboundedReceiver<BrowseRequest>,
    /// Where the answers go back to the browser.
    pub responses: UnboundedSender<BrowseResponse>,
    /// File-create and temp-edit requests.
    pub op_requests: UnboundedReceiver<FileOpRequest>,
    /// File-create and temp-edit responses.
    pub op_responses: UnboundedSender<FileOpResponse>,
    /// Shared cancellation registry for queued/in-flight file operations.
    op_cancels: Arc<OpCancelRegistry>,
}

/// Creates a connected `(FileLink, Wiring)` pair for one SSH connection.
pub(crate) fn channel() -> (FileLink, Wiring) {
    let (requests_tx, requests_rx) = unbounded_channel();
    let (responses_tx, responses_rx) = unbounded_channel();
    let (op_requests_tx, op_requests_rx) = unbounded_channel();
    let (op_responses_tx, op_responses_rx) = unbounded_channel();
    let op_cancels = Arc::new(OpCancelRegistry::default());
    let link = FileLink {
        requests: requests_tx,
        responses: responses_rx,
        op_requests: op_requests_tx,
        op_responses: op_responses_rx,
        op_cancels: Arc::clone(&op_cancels),
        closed: false,
    };
    let wiring = Wiring {
        requests: requests_rx,
        responses: responses_tx,
        op_requests: op_requests_rx,
        op_responses: op_responses_tx,
        op_cancels,
    };
    (link, wiring)
}

/// The application's side of one browsable connection.
///
/// It is taken from the session before the terminal owns it, so the file view keeps
/// a way to ask for directories for as long as the connection lives, and a closed
/// link answers false instead of queueing a request nobody will serve.
pub struct FileLink {
    requests: UnboundedSender<BrowseRequest>,
    responses: UnboundedReceiver<BrowseResponse>,
    op_requests: UnboundedSender<FileOpRequest>,
    op_responses: UnboundedReceiver<FileOpResponse>,
    op_cancels: Arc<OpCancelRegistry>,
    closed: bool,
}

impl FileLink {
    /// A link over the two channels the session created for it.
    #[cfg(test)]
    pub(crate) fn new(
        requests: UnboundedSender<BrowseRequest>,
        responses: UnboundedReceiver<BrowseResponse>,
    ) -> Self {
        let (op_requests, _op_req_rx) = unbounded_channel();
        let (_op_resp_tx, op_responses) = unbounded_channel();
        Self {
            requests,
            responses,
            op_requests,
            op_responses,
            op_cancels: Arc::new(OpCancelRegistry::default()),
            closed: false,
        }
    }

    /// Requests cancellation of a queued or in-flight [`FileOpRequest`] identified by
    /// `request` (e.g. when closing a preview or switching connections, R4).
    pub fn cancel_op(&mut self, request: u64) {
        self.op_cancels.cancel(request);
    }

    /// Asks for something, returning whether the request reached the connection.
    ///
    /// A request that could not be delivered is not silently dropped: the caller
    /// reports the connection as gone instead of waiting for an answer that will
    /// never come.
    pub fn send(&mut self, request: BrowseRequest) -> bool {
        if self.closed {
            return false;
        }
        if self.requests.send(request).is_err() {
            self.closed = true;
            return false;
        }
        true
    }

    /// Every answer that arrived since the last call.
    pub fn drain(&mut self) -> Vec<BrowseResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.responses.try_recv() {
            responses.push(response);
        }
        responses
    }

    /// Sends one [`FileOpRequest`] (`CreateEmptyFile`, `DownloadToTemp`, `UploadFromTemp`).
    pub fn send_op(&mut self, request: FileOpRequest) -> bool {
        if self.closed {
            return false;
        }
        if self.op_requests.send(request).is_err() {
            self.closed = true;
            return false;
        }
        true
    }

    /// Every [`FileOpResponse`] that arrived since the last call.
    pub fn drain_ops(&mut self) -> Vec<FileOpResponse> {
        let mut responses = Vec::new();
        while let Ok(response) = self.op_responses.try_recv() {
            responses.push(response);
        }
        responses
    }

    /// Stops asking; used when the file view or its session is closed.
    pub fn close(&mut self) {
        self.closed = true;
    }

    /// Whether the link stopped accepting requests.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed
    }
}

/// Serves browse and file-operation requests until the connection ends.
///
/// The loop is deliberately separate from the terminal: while a directory is being
/// read the shell keeps reading and writing through its own channel, because both
/// are independent channels of the same connection.
pub(crate) async fn serve(wiring: Wiring, commands: UnboundedSender<Command>) {
    let Wiring {
        mut requests,
        responses,
        mut op_requests,
        op_responses,
        op_cancels,
    } = wiring;
    let mut session: Option<SftpSession> = None;
    let mut browse_open = true;
    let mut ops_open = true;
    while browse_open || ops_open {
        tokio::select! {
            request = requests.recv(), if browse_open => {
                let Some(request) = request else {
                    browse_open = false;
                    continue;
                };
                let number = request.request();
                let response = match answer(&mut session, &commands, request).await {
                    Ok(response) => response,
                    Err(failure) => BrowseResponse::Failed {
                        request: number,
                        failure,
                    },
                };
                if responses.send(response).is_err() {
                    browse_open = false;
                }
            }
            op = op_requests.recv(), if ops_open => {
                let Some(op) = op else {
                    ops_open = false;
                    continue;
                };
                let response = answer_op(&mut session, &commands, &op_cancels, op).await;
                if op_responses.send(response).is_err() {
                    ops_open = false;
                }
            }
        }
    }
    if let Some(session) = session {
        let _ = session.close().await;
    }
}

async fn answer_op(
    session: &mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
    op_cancels: &OpCancelRegistry,
    request: FileOpRequest,
) -> FileOpResponse {
    let number = request.request();
    if op_cancels.is_cancelled(number) {
        op_cancels.finish(number);
        return FileOpResponse::Failed {
            request: number,
            failure: BrowseFailure::Refused {
                reason: "operation cancelled".to_owned(),
            },
        };
    }
    let result = match request {
        FileOpRequest::CreateEmptyFile {
            directory, name, ..
        } => match open_session(session, commands).await {
            Ok(sftp) => create_empty_file(sftp, &directory, &name, number).await,
            Err(failure) => Err(failure),
        },
        FileOpRequest::DownloadToTemp {
            remote_path,
            local_temp_path,
            max_bytes,
            ..
        } => match open_session(session, commands).await {
            Ok(sftp) => {
                download_to_temp(
                    sftp,
                    remote_path,
                    local_temp_path,
                    max_bytes,
                    number,
                    op_cancels,
                )
                .await
            }
            Err(failure) => Err(failure),
        },
        FileOpRequest::UploadFromTemp {
            local_temp_path,
            remote_path,
            expected,
            force,
            ..
        } => match open_session(session, commands).await {
            Ok(sftp) => {
                upload_from_temp(sftp, local_temp_path, remote_path, expected, force, number).await
            }
            Err(failure) => Err(failure),
        },
    };
    op_cancels.finish(number);
    if result
        .as_ref()
        .err()
        .is_some_and(BrowseFailure::is_connection_lost)
    {
        *session = None;
    }
    match result {
        Ok(response) => response,
        Err(failure) => FileOpResponse::Failed {
            request: number,
            failure,
        },
    }
}

async fn create_empty_file(
    session: &SftpSession,
    directory: &str,
    name: &str,
    request: u64,
) -> Result<FileOpResponse, BrowseFailure> {
    if !is_single_name(name) {
        return Err(BrowseFailure::Refused {
            reason: format!("invalid file name '{name}'"),
        });
    }
    let path = join_path(directory, name);
    match session.try_exists(&path).await {
        Ok(true) => return Err(BrowseFailure::AlreadyExists { path }),
        Ok(false) => {}
        Err(error) => return Err(describe(&error, &path)),
    }
    let mut file = session
        .open_with_flags(
            &path,
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
        )
        .await
        .map_err(|error| describe(&error, &path))?;
    let _ = file.shutdown().await;
    Ok(FileOpResponse::EmptyFileCreated { request, path })
}

fn meta_from_sftp(metadata: &russh_sftp::client::fs::Metadata) -> RemoteFileMeta {
    RemoteFileMeta {
        size: metadata.size.unwrap_or(0),
        modified_unix: metadata.mtime.map(u64::from),
        permissions: metadata.permissions.map(|mode| mode & 0o7777),
    }
}

/// Validates that `metadata` describes a regular file (not a directory, symlink, FIFO,
/// socket, or device node).
fn validate_regular_file_metadata(
    metadata: &russh_sftp::client::fs::Metadata,
    remote_path: &str,
    via_symlink: bool,
) -> Result<(), BrowseFailure> {
    let subject = if via_symlink {
        format!("symbolic link target of {remote_path}")
    } else {
        remote_path.to_owned()
    };
    match metadata.file_type() {
        FileType::File => Ok(()),
        FileType::Dir => Err(BrowseFailure::Refused {
            reason: format!("{subject} is a directory"),
        }),
        FileType::Symlink => Err(BrowseFailure::Refused {
            reason: format!("{subject} is a symbolic link rather than a regular file"),
        }),
        FileType::Other => {
            if metadata.permissions.is_none() {
                // Minimal SFTP servers occasionally omit POSIX mode bits altogether;
                // only reject when mode bits prove the target is a special file.
                Ok(())
            } else {
                Err(BrowseFailure::Refused {
                    reason: format!("{subject} is not a regular file"),
                })
            }
        }
    }
}

/// Inspects `remote_path` using `symlink_metadata` first, then follows symlinks with
/// `metadata` to verify the resolved target is an existing regular file (R3, R4).
///
/// Returns `(resolved_target_metadata, is_symlink)`.
async fn inspect_regular_file_target(
    session: &SftpSession,
    remote_path: &str,
) -> Result<(russh_sftp::client::fs::Metadata, bool), BrowseFailure> {
    let link_meta = session
        .symlink_metadata(remote_path)
        .await
        .map_err(|error| describe(&error, remote_path))?;
    if link_meta.file_type() == FileType::Symlink {
        let target_meta = session
            .metadata(remote_path)
            .await
            .map_err(|error| match error {
                SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile => {
                    BrowseFailure::Refused {
                        reason: format!("{remote_path} is a broken symbolic link"),
                    }
                }
                other => describe(&other, remote_path),
            })?;
        validate_regular_file_metadata(&target_meta, remote_path, true)?;
        Ok((target_meta, true))
    } else {
        validate_regular_file_metadata(&link_meta, remote_path, false)?;
        Ok((link_meta, false))
    }
}

async fn download_to_temp(
    session: &SftpSession,
    remote_path: String,
    local_temp_path: PathBuf,
    max_bytes: Option<u64>,
    request: u64,
    op_cancels: &OpCancelRegistry,
) -> Result<FileOpResponse, BrowseFailure> {
    let (metadata, _is_symlink) = inspect_regular_file_target(session, &remote_path).await?;
    let meta = meta_from_sftp(&metadata);
    if let Some(limit) = max_bytes
        && meta.size > limit
    {
        return Err(BrowseFailure::Refused {
            reason: format!(
                "{remote_path} ({} bytes) exceeds the limit of {limit} bytes",
                meta.size
            ),
        });
    }
    if op_cancels.is_cancelled(request) {
        return Err(BrowseFailure::Refused {
            reason: "operation cancelled".to_owned(),
        });
    }
    if let Some(parent) = local_temp_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("could not create temp directory: {error}"),
            })?;
    }
    let mut remote = session
        .open(&remote_path)
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    let mut local = tokio::fs::File::create(&local_temp_path)
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("could not create local temp file: {error}"),
        })?;
    let mut buf = vec![0u8; FILE_OP_CHUNK];
    let mut copied: u64 = 0;
    loop {
        let read_result = tokio::select! {
            biased;
            () = op_cancels.cancelled(request) => {
                drop(local);
                let _ = tokio::fs::remove_file(&local_temp_path).await;
                return Err(BrowseFailure::Refused {
                    reason: "operation cancelled".to_owned(),
                });
            }
            res = remote.read(&mut buf) => res,
        };
        let read = read_result.map_err(|error| BrowseFailure::ConnectionLost {
            reason: error.to_string(),
        })?;
        if read == 0 {
            break;
        }
        copied = copied.saturating_add(read as u64);
        if let Some(limit) = max_bytes
            && copied > limit
        {
            drop(local);
            let _ = tokio::fs::remove_file(&local_temp_path).await;
            return Err(BrowseFailure::Refused {
                reason: format!("{remote_path} exceeded the limit of {limit} bytes while reading"),
            });
        }
        local
            .write_all(&buf[..read])
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("failed writing local temp file: {error}"),
            })?;
    }
    local
        .flush()
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("failed flushing local temp file: {error}"),
        })?;
    Ok(FileOpResponse::DownloadedToTemp {
        request,
        remote_path,
        local_temp_path,
        meta,
    })
}

async fn upload_from_temp(
    session: &SftpSession,
    local_temp_path: PathBuf,
    remote_path: String,
    expected: RemoteFileMeta,
    force: bool,
    request: u64,
) -> Result<FileOpResponse, BrowseFailure> {
    let (current, is_symlink) = inspect_regular_file_target(session, &remote_path).await?;
    let actual = meta_from_sftp(&current);
    if !force && remote_file_changed(&expected, &actual) {
        return Ok(FileOpResponse::Conflict {
            request,
            remote_path,
            expected,
            actual,
        });
    }
    let mut local = tokio::fs::File::open(&local_temp_path)
        .await
        .map_err(|error| BrowseFailure::Refused {
            reason: format!("could not read local temp file: {error}"),
        })?;
    // For symlinks (and existing regular files), open with WRITE | TRUNCATE without
    // unlinking so the symlink itself is preserved and only its regular target is updated.
    let flags = if is_symlink {
        OpenFlags::WRITE | OpenFlags::TRUNCATE
    } else {
        OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE
    };
    let mut remote = session
        .open_with_flags(&remote_path, flags)
        .await
        .map_err(|error| describe(&error, &remote_path))?;
    let mut buf = vec![0u8; FILE_OP_CHUNK];
    loop {
        let read = local
            .read(&mut buf)
            .await
            .map_err(|error| BrowseFailure::Refused {
                reason: format!("failed reading local temp file: {error}"),
            })?;
        if read == 0 {
            break;
        }
        remote
            .write_all(&buf[..read])
            .await
            .map_err(|error| BrowseFailure::ConnectionLost {
                reason: error.to_string(),
            })?;
    }
    remote
        .flush()
        .await
        .map_err(|error| BrowseFailure::ConnectionLost {
            reason: error.to_string(),
        })?;
    let _ = remote.shutdown().await;
    drop(remote);

    let refreshed = session
        .metadata(&remote_path)
        .await
        .map(|meta| meta_from_sftp(&meta))
        .unwrap_or(actual);
    Ok(FileOpResponse::UploadedFromTemp {
        request,
        remote_path,
        meta: refreshed,
    })
}

/// What one answered request produced.
enum Answer {
    /// A directory was read.
    Listed(DirectoryListing),
    /// A change was attempted and reported path by path.
    Changed(MutationOutcome),
}

/// Answers one request, opening the SFTP session on first use.
///
/// A change and a listing differ in one respect that matters here: a listing
/// answers with one failure, while a change answers with a report - every path it
/// reached and every reason the server gave for the ones it did not. That is why a
/// failed delete of a non-empty directory is still an answer: the view must be able
/// to say which items went and which stayed.
async fn answer(
    session: &mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
    request: BrowseRequest,
) -> Result<BrowseResponse, BrowseFailure> {
    let number = request.request();
    let result = match request {
        BrowseRequest::Home { .. } => {
            let sftp = open_session(session, commands).await?;
            // The login directory is asked of the server rather than guessed from
            // the user name: only the server knows where the account starts.
            match canonicalize(sftp, ".").await {
                Ok(home) => read_directory(sftp, home).await.map(Answer::Listed),
                Err(failure) => Err(failure),
            }
        }
        BrowseRequest::List { path, .. } => {
            let sftp = open_session(session, commands).await?;
            read_directory(sftp, path).await.map(Answer::Listed)
        }
        BrowseRequest::CreateDirectory {
            directory, name, ..
        } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(
                create_directory(sftp, &directory, &name).await,
            ))
        }
        BrowseRequest::Rename { from, to, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(rename(sftp, from, to).await))
        }
        BrowseRequest::Delete { path, kind, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(delete(sftp, path, kind).await))
        }
        BrowseRequest::SetPermissions { path, mode, .. } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(set_permissions(sftp, path, mode).await))
        }
    };

    // A session that could not be spoken to is dropped, so the next request opens a
    // fresh channel instead of repeating the same dead one. A refusal about the path
    // keeps the session: the connection is fine, the directory is not.
    if result
        .as_ref()
        .err()
        .is_some_and(BrowseFailure::is_connection_lost)
    {
        *session = None;
    }

    match result? {
        Answer::Listed(listing) => Ok(BrowseResponse::Listed {
            request: number,
            path: listing.path().to_owned(),
            entries: listing.entries().to_vec(),
        }),
        Answer::Changed(outcome) => Ok(BrowseResponse::Changed {
            request: number,
            outcome,
        }),
    }
}

/// Creates one directory, reporting a name that is already taken as exactly that.
///
/// The existence of the target is asked of the server before the create, because the
/// SFTP failure code for "already there" is the same generic failure as every other
/// refusal: without the check the user would read "Failure" and not know that the
/// name was the problem.
async fn create_directory(session: &SftpSession, directory: &str, name: &str) -> MutationOutcome {
    let path = join_path(directory, name);
    let action = MutationAction::CreateDirectory { path: path.clone() };
    let target_kind = Some(FileKind::Directory);
    match session.try_exists(&path).await {
        Ok(true) => {
            return MutationOutcome::refused(
                action,
                BrowseFailure::AlreadyExists { path: path.clone() },
            );
        }
        Ok(false) => {}
        Err(error) => return MutationOutcome::refused(action, describe(&error, &path)),
    }
    match session.create_dir(&path).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(path, target_kind)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &path)),
    }
}

/// Renames one entry inside its own directory.
///
/// The new name must be free: a rename onto an existing entry would silently replace
/// it, which is a deletion nobody asked for. The answer names the path that now
/// exists, so a report reads as the directory's new state.
async fn rename(session: &SftpSession, from: String, to: String) -> MutationOutcome {
    let action = MutationAction::Rename {
        from: from.clone(),
        to: to.clone(),
    };
    if let Err(error) = session.symlink_metadata(&from).await {
        return MutationOutcome::refused(action, describe(&error, &from));
    }
    match session.try_exists(&to).await {
        Ok(true) => {
            return MutationOutcome::refused(
                action,
                BrowseFailure::AlreadyExists { path: to.clone() },
            );
        }
        Ok(false) => {}
        Err(error) => return MutationOutcome::refused(action, describe(&error, &to)),
    }
    match session.rename(&from, &to).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(to, None)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &to)),
    }
}

/// Changes POSIX permissions on one remote entry via SFTP `setstat`.
async fn set_permissions(session: &SftpSession, path: String, mode: u32) -> MutationOutcome {
    let action = MutationAction::SetPermissions {
        path: path.clone(),
        mode,
    };
    if mode > 0o7777 {
        return MutationOutcome::refused(
            action,
            BrowseFailure::Refused {
                reason: format!("invalid permission mode: {mode:o}"),
            },
        );
    }
    let attrs = FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::empty()
    };
    match session.set_metadata(&path, attrs).await {
        Ok(()) => MutationOutcome::new(action, vec![MutationStep::done(path, None)]),
        Err(error) => MutationOutcome::refused(action, describe(&error, &path)),
    }
}

/// Deletes one entry, and everything inside it when it is a directory.
///
/// SFTP has no recursive delete, so the tree is walked first and then removed from
/// the leaves up: a directory is only removed once the paths below it are gone, which
/// is the only order the server accepts. Every step is reported, so a delete that
/// partly happened is visible as the partial result it is.
async fn delete(session: &SftpSession, path: String, kind: FileKind) -> MutationOutcome {
    let action = MutationAction::Delete {
        path: path.clone(),
        kind,
    };
    let (order, mut steps) = removal_order(session, path, kind).await;
    for (path, kind) in order.into_iter().rev() {
        if steps
            .iter()
            .any(|step| !step.is_done() && step.path() == path)
        {
            // The walk already reported this path: a second reason about the same path
            // would read as two different problems.
            continue;
        }
        if kind.is_directory() && has_failed_below(&steps, &path) {
            // Removing it now could only produce "directory not empty", which would
            // point at the wrong path: the real reason is already in the report.
            steps.push(MutationStep::failed(
                path,
                Some(kind),
                BrowseFailure::Refused {
                    reason: "an item inside this directory was not deleted, so the directory was left in place"
                        .to_owned(),
                },
            ));
            continue;
        }
        let outcome = if kind.is_directory() {
            session.remove_dir(&path).await
        } else {
            session.remove_file(&path).await
        };
        match outcome {
            Ok(()) => steps.push(MutationStep::done(path, Some(kind))),
            Err(error) => steps.push(MutationStep::failed(
                path.clone(),
                Some(kind),
                describe(&error, &path),
            )),
        }
    }
    MutationOutcome::new(action, steps)
}

/// Every path under one entry, parents before their contents.
///
/// The walk also reports what it could not read: a directory whose listing is
/// refused stops the walk at that directory instead of inventing its contents. What
/// it returns is the removal order reversed by the caller, and the failures it found
/// on the way.
async fn removal_order(
    session: &SftpSession,
    root: String,
    kind: FileKind,
) -> (Vec<(String, FileKind)>, Vec<MutationStep>) {
    let mut order: Vec<(String, FileKind)> = Vec::new();
    let mut steps: Vec<MutationStep> = Vec::new();
    let mut pending: Vec<(String, Option<FileKind>)> = vec![(root, Some(kind))];
    while let Some((path, known)) = pending.pop() {
        let kind = match known {
            Some(kind) => kind,
            None => match session.symlink_metadata(&path).await {
                Ok(metadata) => kind_of(&metadata),
                Err(error) => {
                    steps.push(MutationStep::failed(
                        path.clone(),
                        None,
                        describe(&error, &path),
                    ));
                    continue;
                }
            },
        };
        if !kind.is_directory() {
            order.push((path, kind));
            continue;
        }
        match session.read_dir(&path).await {
            Ok(children) => {
                order.push((path.clone(), kind));
                for child in children {
                    let name = child.file_name();
                    // "." and ".." are the walk's own navigation, not entries.
                    if !is_single_name(&name) {
                        continue;
                    }
                    pending.push((join_path(&path, &name), Some(kind_of(&child.metadata()))));
                }
            }
            Err(error) => steps.push(MutationStep::failed(
                path.clone(),
                Some(kind),
                describe(&error, &path),
            )),
        }
    }
    (order, steps)
}

/// Whether a path below this directory was already reported as unchanged.
fn has_failed_below(steps: &[MutationStep], directory: &str) -> bool {
    let prefix = format!("{}/", directory.trim_end_matches('/'));
    steps
        .iter()
        .any(|step| !step.is_done() && step.path().starts_with(&prefix))
}

/// What one metadata record says an entry is.
fn kind_of(metadata: &russh_sftp::client::fs::Metadata) -> FileKind {
    match metadata.file_type() {
        FileType::Dir => FileKind::Directory,
        FileType::File => FileKind::File,
        FileType::Symlink => FileKind::Symlink,
        FileType::Other => FileKind::Other,
    }
}

/// Opens a raw SFTP subsystem session over `commands` via [`Command::Sftp`].
async fn open_raw_session(
    commands: &UnboundedSender<Command>,
) -> Result<SftpSession, BrowseFailure> {
    let (reply, answer) = oneshot::channel();
    if commands.send(Command::Sftp(reply)).is_err() {
        return Err(BrowseFailure::ConnectionLost {
            reason: "the SSH connection is no longer open".to_owned(),
        });
    }
    let channel = answer
        .await
        .map_err(|_| BrowseFailure::ConnectionLost {
            reason: "the SSH connection ended before the channel was opened".to_owned(),
        })?
        .map_err(|failure| match failure {
            ChannelFailure::Unavailable { reason } => BrowseFailure::Unavailable { reason },
            ChannelFailure::Lost { reason } => BrowseFailure::ConnectionLost { reason },
        })?;
    let config = Config {
        request_timeout_secs: REQUEST_TIMEOUT_SECS,
        ..Config::default()
    };
    // A server without the subsystem accepts the channel request and then says
    // nothing, so the handshake that never answers is what "no SFTP here" looks
    // like from this side. The reason says which of the two happened.
    SftpSession::new_with_config(channel.into_stream(), config)
        .await
        .map_err(|error| BrowseFailure::Unavailable {
            reason: match error {
                SftpError::Timeout => "the server did not answer the sftp handshake".to_owned(),
                other => other.to_string(),
            },
        })
}

/// The SFTP session of this connection, opened on first use.
async fn open_session<'a>(
    slot: &'a mut Option<SftpSession>,
    commands: &UnboundedSender<Command>,
) -> Result<&'a mut SftpSession, BrowseFailure> {
    if slot.is_none() {
        let opened = open_raw_session(commands).await?;
        *slot = Some(opened);
    }
    slot.as_mut().ok_or(BrowseFailure::Unavailable {
        reason: "the sftp session could not be opened".to_owned(),
    })
}

/// Resolves one path on the server.
async fn canonicalize(session: &SftpSession, path: &str) -> Result<String, BrowseFailure> {
    session
        .canonicalize(path)
        .await
        .map_err(|error| describe(&error, path))
}

/// Reads one directory, classifying what the server did.
async fn read_directory(
    session: &mut SftpSession,
    path: String,
) -> Result<DirectoryListing, BrowseFailure> {
    let mut entries: Vec<DirEntry> = match session.read_dir(&path).await {
        Ok(read_dir) => read_dir
            .filter_map(|entry| {
                let name = entry.file_name();
                let metadata = entry.metadata();
                let kind = kind_of(&metadata);
                let size = match kind {
                    FileKind::Directory => None,
                    _ => metadata.size,
                };
                DirEntry::new(name, kind, size).map(|entry| {
                    entry
                        .with_modified(metadata.mtime.map(u64::from))
                        .with_permissions(metadata.permissions)
                })
            })
            .collect(),
        Err(error) => {
            // A path that exists but is a file is answered by OpenSSH with either a
            // plain failure or "no such file", because a file cannot be opened as a
            // directory. The entry is therefore looked at before the failure is
            // reported: "not a directory" is what the user did, and it says more than
            // the code the server chose.
            let failure = describe(&error, &path);
            if matches!(
                failure,
                BrowseFailure::Refused { .. } | BrowseFailure::NotFound { .. }
            ) && let Ok(metadata) = session.metadata(&path).await
                && !metadata.is_dir()
            {
                return Err(BrowseFailure::NotADirectory { path: path.clone() });
            }
            return Err(failure);
        }
    };
    for entry in &mut entries {
        if entry.kind() == FileKind::Symlink {
            let full = join_path(&path, entry.name());
            if let Ok(target) = session.read_link(&full).await {
                *entry = entry.clone().with_link_target(Some(target));
            }
        }
    }
    Ok(DirectoryListing::new(path, entries))
}

/// The failure one SFTP error describes, named for the path it happened at.
fn describe(error: &SftpError, path: &str) -> BrowseFailure {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => BrowseFailure::NotFound {
                path: path.to_owned(),
            },
            StatusCode::PermissionDenied => BrowseFailure::PermissionDenied {
                path: path.to_owned(),
            },
            StatusCode::NoConnection | StatusCode::ConnectionLost => {
                BrowseFailure::ConnectionLost {
                    reason: status.error_message.clone(),
                }
            }
            other => BrowseFailure::Refused {
                reason: format!("{} ({other})", status.error_message),
            },
        },
        SftpError::Timeout => BrowseFailure::ConnectionLost {
            reason: "the server did not answer the SFTP request".to_owned(),
        },
        SftpError::IO(reason) | SftpError::Limited(reason) => BrowseFailure::ConnectionLost {
            reason: reason.clone(),
        },
        other => BrowseFailure::Refused {
            reason: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_path_is_reported_as_the_path_the_user_asked_for() {
        let status = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::NoSuchFile,
            error_message: "No such file".to_owned(),
            language_tag: String::new(),
        };
        let failure = describe(&SftpError::Status(status), "/home/deploy/文档");
        assert_eq!(
            failure,
            BrowseFailure::NotFound {
                path: "/home/deploy/文档".to_owned()
            }
        );
        assert!(failure.to_string().contains("/home/deploy/文档"));
    }

    #[test]
    fn a_refused_directory_is_not_a_lost_connection() {
        let status = russh_sftp::protocol::Status {
            id: 0,
            status_code: StatusCode::PermissionDenied,
            error_message: "Permission denied".to_owned(),
            language_tag: String::new(),
        };
        let failure = describe(&SftpError::Status(status), "/root");
        assert!(!failure.is_connection_lost());
        assert_eq!(
            failure.path(),
            Some("/root"),
            "the failure names the directory"
        );
    }

    #[test]
    fn a_broken_transport_is_a_lost_connection() {
        let failure = describe(&SftpError::IO("channel closed".to_owned()), "/home");
        assert!(failure.is_connection_lost());
        assert!(!failure.to_string().is_empty());
    }

    #[test]
    fn a_directory_is_left_in_place_when_something_inside_it_was_refused() {
        let steps = vec![
            MutationStep::done("/home/deploy/tree/a.txt", Some(FileKind::File)),
            MutationStep::failed(
                "/home/deploy/tree/sub/locked.txt",
                Some(FileKind::File),
                BrowseFailure::PermissionDenied {
                    path: "/home/deploy/tree/sub/locked.txt".to_owned(),
                },
            ),
        ];
        assert!(
            has_failed_below(&steps, "/home/deploy/tree"),
            "a refused item below stops the directory from being removed"
        );
        assert!(has_failed_below(&steps, "/home/deploy/tree/sub"));
        assert!(
            !has_failed_below(&steps, "/home/deploy/tree/sub/locked.txt"),
            "an item is not below itself"
        );
        assert!(
            !has_failed_below(&steps, "/home/deploy/tre"),
            "a prefix of a name is not a parent directory"
        );
        assert!(
            !has_failed_below(&steps[..1], "/home/deploy/tree"),
            "items that were removed do not stop anything"
        );
    }

    #[test]
    fn a_link_stops_accepting_requests_once_it_is_closed() {
        let (requests, _request_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_responses_tx, responses) = tokio::sync::mpsc::unbounded_channel();
        let mut link = FileLink::new(requests, responses);
        assert!(link.send(BrowseRequest::Home { request: 1 }));
        link.close();
        assert!(link.is_closed());
        assert!(
            !link.send(BrowseRequest::Home { request: 2 }),
            "a closed link must not promise an answer"
        );
        assert!(link.drain().is_empty());
    }

    #[test]
    fn remote_file_changed_detects_size_and_mtime_differences() {
        let base = RemoteFileMeta {
            size: 128,
            modified_unix: Some(1_700_000_000),
            permissions: Some(0o644),
        };
        assert!(!remote_file_changed(&base, &base));
        assert!(remote_file_changed(
            &base,
            &RemoteFileMeta {
                size: 129,
                ..base.clone()
            }
        ));
        assert!(remote_file_changed(
            &base,
            &RemoteFileMeta {
                modified_unix: Some(1_700_000_001),
                ..base.clone()
            }
        ));
        assert!(!remote_file_changed(
            &base,
            &RemoteFileMeta {
                permissions: Some(0o600),
                ..base.clone()
            }
        ));
    }

    #[test]
    fn file_link_routes_file_ops_and_stops_when_closed() {
        let (mut link, mut wiring) = channel();
        let req = FileOpRequest::CreateEmptyFile {
            request: 7,
            directory: "/tmp".to_owned(),
            name: "new.txt".to_owned(),
        };
        assert!(link.send_op(req.clone()));
        assert_eq!(wiring.op_requests.try_recv().ok(), Some(req));
        wiring
            .op_responses
            .send(FileOpResponse::EmptyFileCreated {
                request: 7,
                path: "/tmp/new.txt".to_owned(),
            })
            .expect("send response");
        assert_eq!(
            link.drain_ops(),
            vec![FileOpResponse::EmptyFileCreated {
                request: 7,
                path: "/tmp/new.txt".to_owned(),
            }]
        );
        link.close();
        assert!(!link.send_op(FileOpRequest::CreateEmptyFile {
            request: 8,
            directory: "/tmp".to_owned(),
            name: "other.txt".to_owned(),
        }));
    }

    #[test]
    fn decode_bounded_utf8_rejects_binary_and_handles_truncated_multibyte_boundary() {
        assert_eq!(
            decode_bounded_utf8("/a.txt", b"hello", false).unwrap(),
            "hello"
        );
        assert_eq!(decode_bounded_utf8("/empty.txt", b"", false).unwrap(), "");

        // "你好" is 6 bytes; truncating to 5 bytes splits '好' cleanly back to "你".
        let cjk = "你好".as_bytes();
        assert_eq!(
            decode_bounded_utf8("/cjk.txt", &cjk[..5], true).unwrap(),
            "你"
        );
        // Same incomplete bytes without truncation are genuinely corrupt UTF-8.
        assert!(matches!(
            decode_bounded_utf8("/cjk.txt", &cjk[..5], false),
            Err(BrowseFailure::Refused { .. })
        ));

        // NUL bytes indicate binary content and must be refused even when truncated.
        assert!(matches!(
            decode_bounded_utf8("/bin", b"\x7fELF\x00\x01", false),
            Err(BrowseFailure::Refused { .. })
        ));
        assert!(matches!(
            decode_bounded_utf8("/bin", b"abc\x00def", true),
            Err(BrowseFailure::Refused { .. })
        ));

        // Non-UTF-8 bytes without NUL are also refused.
        assert!(matches!(
            decode_bounded_utf8("/latin1", &[0xff, 0xfe, 0x80], false),
            Err(BrowseFailure::Refused { .. })
        ));
    }

    #[test]
    fn validate_paths_rejects_empty_and_root_delete() {
        assert!(matches!(
            validate_non_empty_path("", "remote path"),
            Err(BrowseFailure::Refused { .. })
        ));
        assert!(matches!(
            validate_non_empty_path("   ", "remote path"),
            Err(BrowseFailure::Refused { .. })
        ));
        for forbidden in [
            "/",
            "///",
            " / ",
            "/.",
            "/..",
            "/tmp/.",
            "/tmp/..",
            "/tmp/..//",
            "/a/b/../..",
            "/a/b/../../",
            ".",
            "..",
            "./",
            "../",
            "../../../..",
            "sub/.",
            "sub/..",
        ] {
            assert!(
                matches!(
                    validate_deletable_path(forbidden),
                    Err(BrowseFailure::Refused { .. })
                ),
                "expected '{forbidden}' to be rejected by validate_deletable_path"
            );
        }
        for allowed in [
            "/tmp/file.txt",
            "/tmp/.hidden",
            "/tmp/..file",
            "/tmp/a/../b",
            "file.txt",
            "sub/dir",
        ] {
            assert!(
                validate_deletable_path(allowed).is_ok(),
                "expected '{allowed}' to be accepted by validate_deletable_path"
            );
        }
    }

    #[test]
    fn split_parent_and_leaf_handles_normalized_relative_and_trailing_slashes() {
        assert_eq!(
            split_parent_and_leaf("/tmp/a.txt", false),
            Some(("/tmp", "a.txt"))
        );
        assert_eq!(
            split_parent_and_leaf("/tmp//a.txt", false),
            Some(("/tmp/", "a.txt"))
        );
        assert_eq!(
            split_parent_and_leaf("/tmp/./a.txt", false),
            Some(("/tmp/.", "a.txt"))
        );
        assert_eq!(
            split_parent_and_leaf("/tmp/sub/../a.txt", false),
            Some(("/tmp/sub/..", "a.txt"))
        );
        assert_eq!(split_parent_and_leaf("a.txt", false), Some((".", "a.txt")));
        assert_eq!(
            split_parent_and_leaf("./a.txt", false),
            Some((".", "a.txt"))
        );
        assert_eq!(split_parent_and_leaf("/a.txt", false), Some(("/", "a.txt")));
        assert_eq!(
            split_parent_and_leaf("///a.txt", false),
            Some(("/", "a.txt"))
        );
        assert_eq!(split_parent_and_leaf("/tmp/a.txt/", false), None);
        assert_eq!(
            split_parent_and_leaf("/tmp/dir/", true),
            Some(("/tmp", "dir"))
        );
        assert_eq!(split_parent_and_leaf("/", true), None);
        assert_eq!(split_parent_and_leaf(".", true), None);
        assert_eq!(split_parent_and_leaf("..", true), None);
        assert_eq!(split_parent_and_leaf("/tmp/.", true), None);
        assert_eq!(split_parent_and_leaf("/tmp/..", true), None);
    }

    #[test]
    fn open_sftp_reports_connection_lost_when_command_channel_is_closed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let (tx, rx) = unbounded_channel::<Command>();
        drop(rx);
        let result = runtime.block_on(SftpClient::open(&tx));
        assert!(matches!(result, Err(BrowseFailure::ConnectionLost { .. })));
    }

    fn find_sftp_server_binary() -> Option<&'static str> {
        [
            "/usr/lib/openssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
            "/usr/libexec/sftp-server",
        ]
        .into_iter()
        .find(|path| Path::new(path).exists())
    }

    struct InProcessSftpServer {
        port: u16,
        known: crate::KnownHostKey,
        task: tokio::task::JoinHandle<()>,
        #[cfg_attr(not(unix), allow(dead_code))]
        readlink_packets: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    fn start_in_process_sftp_server(
        runtime: &tokio::runtime::Runtime,
        sftp_bin: Option<&'static str>,
        seed: u8,
    ) -> InProcessSftpServer {
        start_in_process_sftp_server_in_dir(runtime, sftp_bin, seed, None)
    }

    fn start_in_process_sftp_server_in_dir(
        runtime: &tokio::runtime::Runtime,
        sftp_bin: Option<&'static str>,
        seed: u8,
        working_dir: Option<PathBuf>,
    ) -> InProcessSftpServer {
        use russh::server::{self, ChannelOpenHandle};
        use russh::{Channel, ChannelId};
        use std::collections::HashMap;
        use std::sync::Arc;

        struct SftpPeer {
            sftp_bin: Option<&'static str>,
            working_dir: Option<PathBuf>,
            channels: HashMap<ChannelId, UnboundedSender<Vec<u8>>>,
            readlink_packets: Arc<std::sync::atomic::AtomicUsize>,
        }

        impl server::Handler for SftpPeer {
            type Error = russh::Error;

            async fn auth_password(
                &mut self,
                _: &str,
                _: &str,
            ) -> Result<server::Auth, Self::Error> {
                Ok(server::Auth::Accept)
            }

            async fn channel_open_session(
                &mut self,
                _channel: Channel<server::Msg>,
                reply: ChannelOpenHandle,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                reply.accept().await;
                Ok(())
            }

            async fn subsystem_request(
                &mut self,
                channel: ChannelId,
                name: &str,
                session: &mut server::Session,
            ) -> Result<(), Self::Error> {
                let Some(sftp_bin) = self.sftp_bin else {
                    return session.channel_failure(channel);
                };
                if name != "sftp" {
                    return session.channel_failure(channel);
                }
                let mut cmd = tokio::process::Command::new(sftp_bin);
                cmd.stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null());
                if let Some(dir) = &self.working_dir {
                    cmd.current_dir(dir);
                }
                let mut child = cmd.spawn().map_err(russh::Error::IO)?;
                let mut stdin = child.stdin.take().expect("sftp stdin");
                let mut stdout = child.stdout.take().expect("sftp stdout");
                let (in_tx, mut in_rx) = unbounded_channel::<Vec<u8>>();
                self.channels.insert(channel, in_tx);
                let readlink_packets = Arc::clone(&self.readlink_packets);
                let handle = session.handle();
                tokio::spawn(async move {
                    const SSH_FXP_READLINK: u8 = 19;
                    let mut frame_buf: Vec<u8> = Vec::new();
                    while let Some(chunk) = in_rx.recv().await {
                        frame_buf.extend_from_slice(&chunk);
                        while frame_buf.len() >= 4 {
                            let len = u32::from_be_bytes([
                                frame_buf[0],
                                frame_buf[1],
                                frame_buf[2],
                                frame_buf[3],
                            ]) as usize;
                            if frame_buf.len() < 4usize.saturating_add(len) {
                                break;
                            }
                            if len >= 1 && frame_buf[4] == SSH_FXP_READLINK {
                                readlink_packets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            }
                            frame_buf.drain(..4 + len);
                        }
                        if stdin.write_all(&chunk).await.is_err() {
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                    let _ = stdin.shutdown().await;
                });
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 32 * 1024];
                    loop {
                        match stdout.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if handle.data(channel, buf[..n].to_vec()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = handle.eof(channel).await;
                    let _ = handle.close(channel).await;
                    let _ = child.kill().await;
                });
                session.channel_success(channel)
            }

            async fn data(
                &mut self,
                channel: ChannelId,
                data: &[u8],
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                if let Some(tx) = self.channels.get(&channel) {
                    let _ = tx.send(data.to_vec());
                }
                Ok(())
            }

            async fn channel_eof(
                &mut self,
                channel: ChannelId,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                self.channels.remove(&channel);
                Ok(())
            }

            async fn channel_close(
                &mut self,
                channel: ChannelId,
                _: &mut server::Session,
            ) -> Result<(), Self::Error> {
                self.channels.remove(&channel);
                Ok(())
            }
        }

        let key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]));
        let known = crate::KnownHostKey::Trusted {
            fingerprint: key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let config = Arc::new(server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .expect("bind sftp test server");
        let port = listener.local_addr().expect("local addr").port();
        let readlink_packets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_readlink_packets = Arc::clone(&readlink_packets);
        let task = runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = Arc::clone(&config);
                let working_dir = working_dir.clone();
                let readlink_packets = Arc::clone(&server_readlink_packets);
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(
                        config,
                        socket,
                        SftpPeer {
                            sftp_bin,
                            working_dir,
                            channels: HashMap::new(),
                            readlink_packets,
                        },
                    )
                    .await
                    {
                        let _ = running.await;
                    }
                });
            }
        });
        InProcessSftpServer {
            port,
            known,
            task,
            readlink_packets,
        }
    }

    #[test]
    fn shared_transport_open_sftp_direct_session_supports_all_operations_without_touching_file_link()
     {
        use crate::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
        use shellune_core::AuthMethod;
        use std::time::{Duration, Instant};

        let Some(sftp_bin) = find_sftp_server_binary() else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let server = start_in_process_sftp_server(&runtime, Some(sftp_bin), 41);

        let work_dir = std::env::temp_dir().join(format!(
            "shellune-shared-sftp-direct-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let remote_dir = work_dir.join("remote");
        let local_dir = work_dir.join("local");
        std::fs::create_dir_all(&remote_dir).expect("create remote dir");
        std::fs::create_dir_all(&local_dir).expect("create local dir");

        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                server.port,
                "alice",
                AuthMethod::password("test"),
                PtySize::default(),
                server.known,
            )
            .without_shell(),
        );
        let mut file_link = session.take_file_link().expect("file link");
        let transport = session.shared_transport().expect("shared transport");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(err) => panic!("direct sftp test session failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for connect");
            std::thread::sleep(Duration::from_millis(10));
        }

        let remote_root = remote_dir.to_string_lossy().into_owned();
        let nested_dir = remote_dir.join("sub");
        std::fs::create_dir_all(&nested_dir).expect("create sub dir");

        runtime.block_on(async {
            let client = transport.open_sftp().await.expect("open multiplexed sftp");

            // 1. write_text_file: create new, overwrite existing, refuse directory.
            let notes_path = format!("{remote_root}/notes.txt");
            let first = client
                .write_text_file(&notes_path, "hello 世界\nline2")
                .await
                .expect("write new file");
            assert!(!first.existed_before);
            assert_eq!(first.bytes_written, "hello 世界\nline2".len() as u64);
            assert!(first.meta.is_some());

            let second = client
                .write_text_file(&notes_path, "你好世界")
                .await
                .expect("overwrite file");
            assert!(second.existed_before);
            assert_eq!(second.bytes_written, "你好世界".len() as u64);

            assert!(matches!(
                client.write_text_file(&remote_root, "nope").await,
                Err(BrowseFailure::Refused { .. })
            ));

            // 2. read_text_file: full read, bounded multi-byte truncation, binary & dir rejection.
            let full = client
                .read_text_file(&notes_path, DEFAULT_READ_TEXT_MAX_BYTES)
                .await
                .expect("read full text");
            assert_eq!(full.content, "你好世界");
            assert!(!full.truncated);
            assert_eq!(full.bytes_read, "你好世界".len());
            assert_eq!(full.total_bytes, "你好世界".len() as u64);

            let bounded = client
                .read_text_file(&notes_path, 5)
                .await
                .expect("read bounded cjk text");
            assert_eq!(bounded.content, "你");
            assert!(bounded.truncated);
            assert_eq!(bounded.total_bytes, "你好世界".len() as u64);

            let bin_path = remote_dir.join("blob.bin");
            std::fs::write(&bin_path, b"\x7fELF\x00\x01\x02binary").expect("write bin");
            assert!(matches!(
                client
                    .read_text_file(&bin_path.to_string_lossy(), DEFAULT_READ_TEXT_MAX_BYTES)
                    .await,
                Err(BrowseFailure::Refused { .. })
            ));

            let bad_utf8_path = remote_dir.join("invalid.dat");
            std::fs::write(&bad_utf8_path, [0xffu8, 0xfe, 0x80]).expect("write invalid utf8");
            assert!(matches!(
                client
                    .read_text_file(
                        &bad_utf8_path.to_string_lossy(),
                        DEFAULT_READ_TEXT_MAX_BYTES
                    )
                    .await,
                Err(BrowseFailure::Refused { .. })
            ));

            assert!(matches!(
                client
                    .read_text_file(&remote_root, DEFAULT_READ_TEXT_MAX_BYTES)
                    .await,
                Err(BrowseFailure::Refused { .. })
            ));

            // 3. list_dir: sorted entries, metadata populated, cap truncation, NotADirectory on file.
            let listing = client
                .list_dir(&remote_root, DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list dir");
            assert!(!listing.truncated);
            assert_eq!(listing.total_entries, 4);
            assert_eq!(listing.entries[0].name(), "sub");
            assert!(listing.entries[0].is_directory());
            let notes_entry = listing
                .entries
                .iter()
                .find(|entry| entry.name() == "notes.txt")
                .expect("notes entry");
            assert_eq!(notes_entry.size(), Some("你好世界".len() as u64));
            assert!(notes_entry.permissions().is_some());
            assert!(notes_entry.modified().is_some());

            let capped = client.list_dir(&remote_root, 2).await.expect("capped list");
            assert!(capped.truncated);
            assert_eq!(capped.total_entries, 4);
            assert_eq!(capped.entries.len(), 2);

            assert!(matches!(
                client.list_dir(&notes_path, 10).await,
                Err(BrowseFailure::NotADirectory { .. })
            ));

            // 4. upload_file: upload binary, refuse overwrite when false, overwrite when true.
            let local_src = local_dir.join("payload.bin");
            let payload: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
            std::fs::write(&local_src, &payload).expect("write local src");
            let remote_upload = format!("{remote_root}/uploaded.bin");

            let uploaded = client
                .upload_file(&local_src, &remote_upload, false)
                .await
                .expect("upload new");
            assert_eq!(uploaded.bytes_transferred, payload.len() as u64);
            assert_eq!(
                std::fs::read(remote_dir.join("uploaded.bin")).unwrap(),
                payload
            );

            assert!(matches!(
                client.upload_file(&local_src, &remote_upload, false).await,
                Err(BrowseFailure::AlreadyExists { .. })
            ));

            let short_src = local_dir.join("short.bin");
            std::fs::write(&short_src, b"short\x00data").expect("write short");
            let overwritten = client
                .upload_file(&short_src, &remote_upload, true)
                .await
                .expect("overwrite upload");
            assert_eq!(overwritten.bytes_transferred, 10);
            assert_eq!(
                std::fs::read(remote_dir.join("uploaded.bin")).unwrap(),
                b"short\x00data"
            );

            // 5. download_file: creates parent dirs, verifies bytes, enforces overwrite flag.
            let local_dst = local_dir.join("nested").join("downloaded.bin");
            let downloaded = client
                .download_file(&remote_upload, &local_dst, false)
                .await
                .expect("download");
            assert_eq!(downloaded.bytes_transferred, 10);
            assert_eq!(std::fs::read(&local_dst).unwrap(), b"short\x00data");

            assert!(matches!(
                client
                    .download_file(&remote_upload, &local_dst, false)
                    .await,
                Err(BrowseFailure::AlreadyExists { .. })
            ));

            let redownloaded = client
                .download_file(&notes_path, &local_dst, true)
                .await
                .expect("overwrite download");
            assert_eq!(redownloaded.bytes_transferred, "你好世界".len() as u64);
            assert_eq!(std::fs::read_to_string(&local_dst).unwrap(), "你好世界");

            // 6. rename_path: normal rename, collision refusal, overwrite rename.
            let renamed_path = format!("{remote_root}/renamed.txt");
            client
                .rename_path(&notes_path, &renamed_path, false)
                .await
                .expect("rename");
            assert!(!remote_dir.join("notes.txt").exists());
            assert_eq!(
                std::fs::read_to_string(remote_dir.join("renamed.txt")).unwrap(),
                "你好世界"
            );

            let other_path = format!("{remote_root}/other.txt");
            client
                .write_text_file(&other_path, "other")
                .await
                .expect("write other");
            assert!(matches!(
                client.rename_path(&other_path, &renamed_path, false).await,
                Err(BrowseFailure::AlreadyExists { .. })
            ));
            client
                .rename_path(&other_path, &renamed_path, true)
                .await
                .expect("overwrite rename");
            assert_eq!(
                std::fs::read_to_string(remote_dir.join("renamed.txt")).unwrap(),
                "other"
            );

            // 7. delete_path: refuse root, delete file, refuse non-empty dir without recursive,
            //    recursively delete directory tree.
            assert!(matches!(
                client.delete_path("/", true).await,
                Err(BrowseFailure::Refused { .. })
            ));

            let del_file = client
                .delete_path(&renamed_path, false)
                .await
                .expect("delete file");
            assert_eq!(del_file.kind, FileKind::File);
            assert_eq!(del_file.removed_paths, vec![renamed_path.clone()]);
            assert!(!remote_dir.join("renamed.txt").exists());

            let child_file = format!("{remote_root}/sub/child.txt");
            client
                .write_text_file(&child_file, "inside")
                .await
                .expect("write child");
            let sub_str = nested_dir.to_string_lossy().into_owned();
            assert!(client.delete_path(&sub_str, false).await.is_err());

            let del_dir = client
                .delete_path(&sub_str, true)
                .await
                .expect("recursive delete");
            assert_eq!(del_dir.kind, FileKind::Directory);
            assert!(del_dir.outcome.succeeded());
            assert_eq!(del_dir.removed_paths.len(), 2);
            assert!(!nested_dir.exists());

            client.close().await.expect("close sftp client");
        });

        // FileLink UI state was never disturbed by SharedSshTransport::open_sftp.
        assert!(file_link.drain().is_empty());
        assert!(file_link.drain_ops().is_empty());
        assert!(transport.is_alive());

        // FileLink can still browse independently over its own channel.
        assert!(file_link.send(BrowseRequest::List {
            request: 99,
            path: remote_root,
        }));
        let browse_deadline = Instant::now() + Duration::from_secs(10);
        let listed = loop {
            if let Some(resp) = file_link.drain().into_iter().next() {
                break resp;
            }
            assert!(
                Instant::now() < browse_deadline,
                "file link browse timed out"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(matches!(listed, BrowseResponse::Listed { request: 99, .. }));

        drop(transport);
        session.close();
        server.task.abort();
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn shared_transport_open_sftp_jump_chain_multiplexes_through_hop() {
        use crate::jumpserver::JumpServer;
        use crate::{ChainEvent, ChainRequest, ChainSession, HopAuth, PtySize};
        use shellune_core::{AuthMethod, HostConfig};
        use std::time::{Duration, Instant};

        let Some(sftp_bin) = find_sftp_server_binary() else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");

        let mut jump = JumpServer::start().expect("start jump server");
        let target_server = start_in_process_sftp_server(&runtime, Some(sftp_bin), 53);

        let work_dir = std::env::temp_dir().join(format!(
            "shellune-shared-sftp-chain-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&work_dir).expect("create work dir");

        let jump_host =
            HostConfig::new("bastion", jump.host(), jump.port(), "jump").expect("jump host config");
        let mut target_host = HostConfig::new("target", "127.0.0.1", target_server.port, "deploy")
            .expect("target host config");
        target_host.set_jumps([jump_host.id()]);

        let request = ChainRequest::new(
            vec![jump_host.clone(), target_host.clone()],
            target_host.id(),
            vec![
                HopAuth::new(jump_host.id(), AuthMethod::password("jump"), jump.known()),
                HopAuth::new(
                    target_host.id(),
                    AuthMethod::password("target"),
                    target_server.known,
                ),
            ],
            PtySize::default(),
        )
        .without_shell();

        let mut chain = ChainSession::connect(request);
        let transport = chain.shared_transport().expect("chain shared transport");
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut connected = false;
            for event in chain.drain() {
                match event {
                    ChainEvent::Connected { .. } => connected = true,
                    ChainEvent::Failed(err) => panic!("jump chain failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline, "chain connect timed out");
            std::thread::sleep(Duration::from_millis(10));
        }

        let work_root = work_dir.to_string_lossy().into_owned();
        runtime.block_on(async {
            let client = transport
                .open_sftp()
                .await
                .expect("open sftp over jump chain");
            let path = format!("{work_root}/via-jump.txt");
            client
                .write_text_file(&path, "through bastion")
                .await
                .expect("write via jump");
            let read = client
                .read_text_file(&path, DEFAULT_READ_TEXT_MAX_BYTES)
                .await
                .expect("read via jump");
            assert_eq!(read.content, "through bastion");

            let listing = client
                .list_dir(&work_root, DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list via jump");
            assert!(listing.entries.iter().any(|e| e.name() == "via-jump.txt"));

            let moved = format!("{work_root}/via-jump-renamed.txt");
            client
                .rename_path(&path, &moved, false)
                .await
                .expect("rename via jump");
            client
                .delete_path(&moved, false)
                .await
                .expect("delete via jump");
            assert!(!work_dir.join("via-jump-renamed.txt").exists());
            client.close().await.expect("close chain sftp");
        });

        assert_eq!(
            jump.direct_tcpip_requests(),
            vec![format!("127.0.0.1:{}", target_server.port)]
        );
        assert!(transport.is_alive());

        drop(transport);
        chain.close();
        target_server.task.abort();
        jump.stop();
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn shared_transport_open_sftp_reports_unavailable_without_dropping_transport() {
        use crate::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
        use shellune_core::AuthMethod;
        use std::time::{Duration, Instant};

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let server = start_in_process_sftp_server(&runtime, None, 67);
        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                server.port,
                "ops",
                AuthMethod::password("any"),
                PtySize::default(),
                server.known,
            )
            .without_shell(),
        );
        let transport = session.shared_transport().expect("shared transport");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(err) => panic!("session failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }

        let err = runtime
            .block_on(transport.open_sftp())
            .err()
            .expect("server refused sftp subsystem");
        assert!(
            matches!(err, BrowseFailure::Unavailable { .. }),
            "expected Unavailable, got {err:?}"
        );
        assert!(
            transport.is_alive(),
            "refused SFTP subsystem must not tear down the SSH transport"
        );

        drop(transport);
        session.close();
        server.task.abort();
    }

    #[test]
    fn sftp_client_guards_self_rename_root_delete_and_relative_list_dir() {
        use crate::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
        use shellune_core::AuthMethod;
        use std::time::{Duration, Instant};

        let Some(sftp_bin) = find_sftp_server_binary() else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");

        let work_dir = std::env::temp_dir().join(format!(
            "shellune-sftp-safety-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let home_dir = work_dir.join("home");
        let sub_dir = home_dir.join("subdir");
        let sibling_dir = work_dir.join("sibling");
        let real_dir = home_dir.join("real_dir");
        std::fs::create_dir_all(&sub_dir).expect("create subdir");
        std::fs::create_dir_all(&sibling_dir).expect("create sibling");
        std::fs::create_dir_all(&real_dir).expect("create real_dir");

        std::fs::write(home_dir.join("a.txt"), "precious-content").expect("write a.txt");
        std::fs::write(sub_dir.join("target.txt"), "sub-target").expect("write target.txt");
        std::fs::write(sibling_dir.join("sib.txt"), "sib-content").expect("write sib.txt");
        std::fs::write(real_dir.join("shared.txt"), "shared-content").expect("write shared.txt");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("target.txt", sub_dir.join("link_to_target")).expect("symlink in subdir");
            symlink("sib.txt", sibling_dir.join("link_to_sib")).expect("symlink in sibling");
            symlink(&real_dir, home_dir.join("link_dir")).expect("symlink parent dir");
            symlink("/", home_dir.join("root_link")).expect("symlink to root");
        }

        let canonical_work = std::fs::canonicalize(&work_dir)
            .expect("canonical work_dir")
            .to_string_lossy()
            .into_owned();
        let canonical_home = std::fs::canonicalize(&home_dir)
            .expect("canonical home_dir")
            .to_string_lossy()
            .into_owned();
        let canonical_sub = std::fs::canonicalize(&sub_dir)
            .expect("canonical sub_dir")
            .to_string_lossy()
            .into_owned();
        let canonical_sibling = std::fs::canonicalize(&sibling_dir)
            .expect("canonical sibling_dir")
            .to_string_lossy()
            .into_owned();

        let server = start_in_process_sftp_server_in_dir(
            &runtime,
            Some(sftp_bin),
            73,
            Some(home_dir.clone()),
        );
        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                server.port,
                "alice",
                AuthMethod::password("test"),
                PtySize::default(),
                server.known,
            )
            .without_shell(),
        );
        let transport = session.shared_transport().expect("shared transport");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(err) => panic!("session failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for connect");
            std::thread::sleep(Duration::from_millis(10));
        }

        runtime.block_on(async {
            let client = transport.open_sftp().await.expect("open sftp");

            // --- Finding 1: rename_path(..., overwrite = true) must not delete same entry ---
            let a_abs = format!("{canonical_home}/a.txt");
            let same_spellings = [
                format!("{canonical_home}//a.txt"),
                format!("{canonical_home}/./a.txt"),
                format!("{canonical_home}/subdir/../a.txt"),
                "a.txt".to_owned(),
                "./a.txt".to_owned(),
            ];
            for alt in &same_spellings {
                client
                    .rename_path(&a_abs, alt, true)
                    .await
                    .unwrap_or_else(|err| panic!("self-rename {a_abs} -> {alt} failed: {err}"));
                assert_eq!(
                    std::fs::read_to_string(home_dir.join("a.txt")).unwrap(),
                    "precious-content",
                    "self-rename {a_abs} -> {alt} must preserve file contents"
                );
            }
            // Reverse direction: relative source to absolute destination.
            client
                .rename_path("a.txt", &a_abs, true)
                .await
                .expect("relative-to-absolute self-rename");
            assert_eq!(
                std::fs::read_to_string(home_dir.join("a.txt")).unwrap(),
                "precious-content"
            );
            // Trailing slash on regular file destination is not a valid no-op and must not delete.
            assert!(
                client
                    .rename_path(&a_abs, &format!("{a_abs}/"), true)
                    .await
                    .is_err()
            );
            assert_eq!(
                std::fs::read_to_string(home_dir.join("a.txt")).unwrap(),
                "precious-content"
            );

            #[cfg(unix)]
            {
                let via_link = format!("{canonical_home}/link_dir/shared.txt");
                let via_real = format!("{canonical_home}/real_dir/shared.txt");
                client
                    .rename_path(&via_link, &via_real, true)
                    .await
                    .expect("symlinked parent self-rename overwrite=true");
                client
                    .rename_path(&via_link, &via_real, false)
                    .await
                    .expect("symlinked parent self-rename overwrite=false");
                assert_eq!(
                    std::fs::read_to_string(real_dir.join("shared.txt")).unwrap(),
                    "shared-content"
                );

                // Renaming a symlink entry onto its own target is NOT a self-rename.
                let link_file_path = home_dir.join("link_to_other");
                let other_file_path = home_dir.join("other_target.txt");
                std::fs::write(&other_file_path, "replace-me").expect("write other_target");
                std::os::unix::fs::symlink(&other_file_path, &link_file_path)
                    .expect("create file symlink");
                client
                    .rename_path(
                        &link_file_path.to_string_lossy(),
                        &other_file_path.to_string_lossy(),
                        true,
                    )
                    .await
                    .expect("rename symlink onto target");
                assert!(!link_file_path.exists());
                assert!(
                    std::fs::symlink_metadata(&other_file_path)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
            }

            // --- Finding 2: delete_path rejects root bypasses and '.' / '..' ---
            for forbidden in [
                "/",
                "///",
                "/.",
                "/..",
                "/tmp/..",
                "/a/b/../..",
                "../../../..",
                ".",
                "..",
                "./",
                "../",
                "subdir/.",
                "subdir/..",
            ] {
                assert!(
                    matches!(
                        client.delete_path(forbidden, true).await,
                        Err(BrowseFailure::Refused { .. })
                    ),
                    "delete_path('{forbidden}', true) must be refused"
                );
            }
            assert!(
                home_dir.join("a.txt").exists(),
                "refused '.' / '..' deletes must leave cwd files intact"
            );

            #[cfg(unix)]
            {
                // Trailing slash on symlink-to-root follows symlink -> server canonicalizes to '/' -> refused!
                let root_link_slash = format!("{canonical_home}/root_link/");
                assert!(matches!(
                    client.delete_path(&root_link_slash, true).await,
                    Err(BrowseFailure::Refused { .. })
                ));
                assert!(
                    std::fs::symlink_metadata(home_dir.join("root_link")).is_ok(),
                    "refused trailing-slash symlink-to-root must remain untouched"
                );

                // Without trailing slash, symlink_metadata reports Symlink -> removes only the link itself.
                let root_link = format!("{canonical_home}/root_link");
                let deleted_link = client
                    .delete_path(&root_link, true)
                    .await
                    .expect("delete symlink to root removes only the symlink");
                assert_eq!(deleted_link.kind, FileKind::Symlink);
                assert!(std::fs::symlink_metadata(home_dir.join("root_link")).is_err());
            }

            // --- Finding 3: list_dir resolves relative paths via server canonicalize ---
            let empty_list = client
                .list_dir("", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list empty");
            assert_eq!(empty_list.path, canonical_home);

            let dot_list = client
                .list_dir(".", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list dot");
            assert_eq!(dot_list.path, canonical_home);

            let sub_list = client
                .list_dir("subdir", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list relative subdir");
            assert_eq!(sub_list.path, canonical_sub);
            assert!(sub_list.entries.iter().any(|e| e.name() == "target.txt"));
            #[cfg(unix)]
            {
                let link_entry = sub_list
                    .entries
                    .iter()
                    .find(|e| e.name() == "link_to_target")
                    .expect("link_to_target entry");
                assert_eq!(link_entry.link_target(), Some("target.txt"));
            }

            let dot_sub_list = client
                .list_dir("./subdir", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list ./subdir");
            assert_eq!(dot_sub_list.path, canonical_sub);

            let parent_list = client
                .list_dir("..", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list ..");
            assert_eq!(parent_list.path, canonical_work);
            assert!(parent_list.entries.iter().any(|e| e.name() == "home"));
            assert!(parent_list.entries.iter().any(|e| e.name() == "sibling"));

            let sibling_list = client
                .list_dir("../sibling", DEFAULT_LIST_DIR_LIMIT)
                .await
                .expect("list ../sibling");
            assert_eq!(sibling_list.path, canonical_sibling);
            #[cfg(unix)]
            {
                let sib_link = sibling_list
                    .entries
                    .iter()
                    .find(|e| e.name() == "link_to_sib")
                    .expect("link_to_sib entry");
                assert_eq!(sib_link.link_target(), Some("sib.txt"));
            }

            // Relative path pointing to a regular file still reports NotADirectory with resolved path.
            let not_dir = client
                .list_dir("subdir/target.txt", DEFAULT_LIST_DIR_LIMIT)
                .await;
            assert!(matches!(
                not_dir,
                Err(BrowseFailure::NotADirectory { ref path }) if path == &format!("{canonical_sub}/target.txt")
            ));

            // Relative missing path reports NotFound.
            assert!(matches!(
                client
                    .list_dir("does_not_exist", DEFAULT_LIST_DIR_LIMIT)
                    .await,
                Err(BrowseFailure::NotFound { .. })
            ));

            client.close().await.expect("close sftp");
        });

        drop(transport);
        session.close();
        server.task.abort();
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn validate_regular_file_metadata_rejects_directories_symlinks_and_special_files() {
        let regular = FileAttributes {
            permissions: Some(0o100644),
            ..FileAttributes::empty()
        };
        assert!(validate_regular_file_metadata(&regular, "/tmp/a.txt", false).is_ok());

        let dir = FileAttributes {
            permissions: Some(0o040755),
            ..FileAttributes::empty()
        };
        assert!(matches!(
            validate_regular_file_metadata(&dir, "/tmp/dir", false),
            Err(BrowseFailure::Refused { .. })
        ));

        let fifo = FileAttributes {
            permissions: Some(0o010644),
            ..FileAttributes::empty()
        };
        assert!(matches!(
            validate_regular_file_metadata(&fifo, "/tmp/pipe", true),
            Err(BrowseFailure::Refused { reason }) if reason.contains("not a regular file")
        ));

        let unknown_mode = FileAttributes::empty();
        assert!(validate_regular_file_metadata(&unknown_mode, "/tmp/no-mode", false).is_ok());
    }

    #[test]
    fn sftp_external_edit_preserves_symlinks_rejects_non_regular_and_supports_bounded_preview_cancel()
     {
        use std::time::{Duration, Instant};

        use crate::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
        use shellune_core::AuthMethod;

        let Some(sftp_bin) = find_sftp_server_binary() else {
            eprintln!("SKIPPED sftp symlink/preview test: sftp-server binary not found");
            return;
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");

        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let work_dir = std::env::temp_dir().join(format!("sl-sftp-{short_id}"));
        std::fs::create_dir_all(&work_dir).expect("create work_dir");
        let target_file = work_dir.join("real.conf");
        std::fs::write(&target_file, "initial=1\n").expect("write target");
        let subdir = work_dir.join("sub");
        std::fs::create_dir_all(&subdir).expect("create subdir");
        let png_bytes: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
        let image_file = work_dir.join("preview.png");
        std::fs::write(&image_file, &png_bytes).expect("write image");
        let big_file = work_dir.join("big.bin");
        std::fs::write(&big_file, vec![0xAB; 4096]).expect("write big");

        #[cfg(unix)]
        let (link_file, link_dir, broken_link, socket_path, _sock_listener) = {
            let link_file = work_dir.join("conf.link");
            std::os::unix::fs::symlink(&target_file, &link_file).expect("symlink file");
            let link_dir = work_dir.join("dir.link");
            std::os::unix::fs::symlink(&subdir, &link_dir).expect("symlink dir");
            let broken_link = work_dir.join("broken.link");
            std::os::unix::fs::symlink(work_dir.join("missing.txt"), &broken_link)
                .expect("broken symlink");
            let socket_path = work_dir.join("s.sock");
            let listener =
                std::os::unix::net::UnixListener::bind(&socket_path).expect("bind unix socket");
            (link_file, link_dir, broken_link, socket_path, listener)
        };

        let server = start_in_process_sftp_server_in_dir(
            &runtime,
            Some(sftp_bin),
            89,
            Some(work_dir.clone()),
        );
        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                server.port,
                "alice",
                AuthMethod::password("test"),
                PtySize::default(),
                server.known,
            )
            .without_shell(),
        );
        let mut file_link = session.take_file_link().expect("take file link");
        let transport = session.shared_transport().expect("shared transport");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(err) => panic!("session failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for connect");
            std::thread::sleep(Duration::from_millis(10));
        }

        let wait_op = |link: &mut FileLink| -> FileOpResponse {
            let limit = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(resp) = link.drain_ops().into_iter().next() {
                    return resp;
                }
                assert!(
                    Instant::now() < limit,
                    "timed out waiting for FileOpResponse"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        #[cfg(unix)]
        {
            // 1. Download & upload through a symlink updates target while preserving the symlink.
            let temp_edit = work_dir.join("local-edit.tmp");
            assert!(file_link.send_op(FileOpRequest::DownloadToTemp {
                request: 1,
                remote_path: link_file.to_string_lossy().into_owned(),
                local_temp_path: temp_edit.clone(),
                max_bytes: Some(1024 * 1024),
            }));
            let meta = match wait_op(&mut file_link) {
                FileOpResponse::DownloadedToTemp {
                    request: 1, meta, ..
                } => meta,
                other => panic!("expected DownloadedToTemp, got {other:?}"),
            };
            assert_eq!(std::fs::read_to_string(&temp_edit).unwrap(), "initial=1\n");

            std::fs::write(&temp_edit, "updated=2\n").expect("modify temp file");
            assert!(file_link.send_op(FileOpRequest::UploadFromTemp {
                request: 2,
                local_temp_path: temp_edit.clone(),
                remote_path: link_file.to_string_lossy().into_owned(),
                expected: meta.clone(),
                force: false,
            }));
            match wait_op(&mut file_link) {
                FileOpResponse::UploadedFromTemp { request: 2, .. } => {}
                other => panic!("expected UploadedFromTemp, got {other:?}"),
            }
            assert!(
                std::fs::symlink_metadata(&link_file)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "upload through symlink must preserve the symlink entry itself"
            );
            assert_eq!(
                std::fs::read_to_string(&target_file).unwrap(),
                "updated=2\n"
            );

            // 2. Refuse symlink-to-directory, broken symlink, and Unix socket on both download & upload.
            for (req_id, bad_path) in [
                (3u64, &link_dir),
                (4u64, &broken_link),
                (5u64, &socket_path),
            ] {
                let bad_str = bad_path.to_string_lossy().into_owned();
                let dl_temp = work_dir.join(format!("bad-{req_id}.tmp"));
                assert!(file_link.send_op(FileOpRequest::DownloadToTemp {
                    request: req_id,
                    remote_path: bad_str.clone(),
                    local_temp_path: dl_temp,
                    max_bytes: Some(1024),
                }));
                assert!(
                    matches!(
                        wait_op(&mut file_link),
                        FileOpResponse::Failed {
                            request,
                            failure: BrowseFailure::Refused { .. }
                        } if request == req_id
                    ),
                    "DownloadToTemp must refuse non-regular path {bad_str}"
                );

                let up_id = req_id + 10;
                assert!(file_link.send_op(FileOpRequest::UploadFromTemp {
                    request: up_id,
                    local_temp_path: temp_edit.clone(),
                    remote_path: bad_str.clone(),
                    expected: meta.clone(),
                    force: true,
                }));
                assert!(
                    matches!(
                        wait_op(&mut file_link),
                        FileOpResponse::Failed {
                            request,
                            failure: BrowseFailure::Refused { .. }
                        } if request == up_id
                    ),
                    "UploadFromTemp must refuse non-regular path {bad_str}"
                );
            }
        }

        // 3. FileLink::cancel_op cancels queued DownloadToTemp cleanly without writing file.
        let cancelled_temp = work_dir.join("cancelled.tmp");
        file_link.cancel_op(99);
        assert!(file_link.send_op(FileOpRequest::DownloadToTemp {
            request: 99,
            remote_path: image_file.to_string_lossy().into_owned(),
            local_temp_path: cancelled_temp.clone(),
            max_bytes: Some(DEFAULT_PREVIEW_IMAGE_MAX_BYTES as u64),
        }));
        assert!(matches!(
            wait_op(&mut file_link),
            FileOpResponse::Failed {
                request: 99,
                failure: BrowseFailure::Refused { ref reason }
            } if reason.contains("cancelled")
        ));
        assert!(!cancelled_temp.exists());

        // 4. SftpClient::read_bytes_bounded & cancellation for image previews.
        runtime.block_on(async {
            let client = transport.open_sftp().await.expect("open sftp");

            let read = client
                .read_bytes_bounded(
                    &image_file.to_string_lossy(),
                    DEFAULT_PREVIEW_IMAGE_MAX_BYTES,
                )
                .await
                .expect("read png bytes");
            assert_eq!(read.bytes, png_bytes);
            assert_eq!(read.total_bytes, png_bytes.len() as u64);

            let oversized = client
                .read_bytes_bounded(&big_file.to_string_lossy(), 1024)
                .await;
            assert!(matches!(oversized, Err(BrowseFailure::Refused { .. })));

            let cancel = Cancel::new();
            cancel.fire();
            let cancelled = client
                .read_bytes_bounded_cancellable(&image_file.to_string_lossy(), 1024, &cancel)
                .await;
            assert!(matches!(
                cancelled,
                Err(BrowseFailure::Refused { ref reason }) if reason.contains("cancelled")
            ));

            client.close().await.expect("close sftp");
        });

        drop(transport);
        session.close();
        server.task.abort();
        let _ = std::fs::remove_dir_all(&work_dir);
    }

    #[cfg(unix)]
    #[test]
    fn sftp_list_dir_without_symlinks_never_probes_readlink() {
        use crate::{ConnectRequest, PtySize, RemoteEvent, RemoteSession};
        use shellune_core::AuthMethod;
        use std::os::unix::fs::symlink;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        let Some(sftp_bin) = find_sftp_server_binary() else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");

        let work_dir = std::env::temp_dir().join(format!(
            "shellune-sftp-no-readlink-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let sub_dir = work_dir.join("real-dir");
        std::fs::create_dir_all(&sub_dir).expect("create sub_dir");
        std::fs::write(work_dir.join("alpha.txt"), "hello").expect("write alpha");
        symlink("alpha.txt", work_dir.join("link-file")).expect("symlink file");
        symlink(&sub_dir, work_dir.join("link-dir")).expect("symlink dir");
        symlink(
            "/nonexistent-target-for-test",
            work_dir.join("link-dangling"),
        )
        .expect("dangling symlink");

        let canonical_work = std::fs::canonicalize(&work_dir)
            .expect("canonical work_dir")
            .to_string_lossy()
            .into_owned();

        let server = start_in_process_sftp_server(&runtime, Some(sftp_bin), 89);
        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                server.port,
                "alice",
                AuthMethod::password("test"),
                PtySize::default(),
                server.known,
            )
            .without_shell(),
        );
        let transport = session.shared_transport().expect("shared transport");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut connected = false;
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => connected = true,
                    RemoteEvent::Failed(err) => panic!("session failed: {err}"),
                    _ => {}
                }
            }
            if connected {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for connect");
            std::thread::sleep(Duration::from_millis(10));
        }

        runtime.block_on(async {
            let client = transport.open_sftp().await.expect("open sftp");

            // 1. list_dir_without_symlinks must list symlinks without ANY SSH_FXP_READLINK RPC.
            let shallow = client
                .list_dir_without_symlinks(&canonical_work, 100)
                .await
                .expect("shallow list_dir");
            assert_eq!(
                server.readlink_packets.load(Ordering::SeqCst),
                0,
                "list_dir_without_symlinks must never send SSH_FXP_READLINK packets"
            );
            assert!(!shallow.truncated);
            assert_eq!(shallow.total_entries, 5);
            let symlinks: Vec<_> = shallow
                .entries
                .iter()
                .filter(|entry| entry.kind() == FileKind::Symlink)
                .collect();
            assert_eq!(symlinks.len(), 3, "all three symlinks must be listed");
            for link in &symlinks {
                assert_eq!(
                    link.link_target(),
                    None,
                    "symlink {} must not have been probed via read_link",
                    link.name()
                );
            }

            // 2. Bounded max_entries truncation still works with zero read_link RPCs.
            let bounded = client
                .list_dir_without_symlinks(&canonical_work, 2)
                .await
                .expect("bounded shallow list_dir");
            assert_eq!(bounded.entries.len(), 2);
            assert_eq!(bounded.total_entries, 5);
            assert!(bounded.truncated);
            assert_eq!(
                server.readlink_packets.load(Ordering::SeqCst),
                0,
                "bounded list_dir_without_symlinks must still issue zero read_link RPCs"
            );

            // 3. Contrast: standard list_dir DOES probe symlinks for the file browser.
            let full = client
                .list_dir(&canonical_work, 100)
                .await
                .expect("full list_dir");
            assert!(
                server.readlink_packets.load(Ordering::SeqCst) >= 3,
                "standard list_dir should resolve symlinks for file browser display"
            );
            let link_file = full
                .entries
                .iter()
                .find(|entry| entry.name() == "link-file")
                .expect("link-file present");
            assert_eq!(link_file.link_target(), Some("alpha.txt"));

            client.close().await.expect("close sftp");
        });

        drop(transport);
        session.close();
        server.task.abort();
        let _ = std::fs::remove_dir_all(&work_dir);
    }
}
