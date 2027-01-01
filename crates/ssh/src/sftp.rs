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
use russh_sftp::client::{Config, RawSftpSession, SftpSession};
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
        let raw_entries: Vec<DirEntry> =
            match read_entries_high_level(&self.session, &resolved).await {
                Ok(entries) => entries,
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

    /// Creates one remote directory at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::AlreadyExists`] if `path` already exists, or another
    /// [`BrowseFailure`] on permission, missing-parent, or transport errors.
    pub async fn create_dir(&self, path: &str) -> Result<(), BrowseFailure> {
        validate_non_empty_path(path, "remote directory")?;
        match self.session.try_exists(path).await {
            Ok(true) => {
                return Err(BrowseFailure::AlreadyExists {
                    path: path.to_owned(),
                });
            }
            Ok(false) => {}
            Err(error) => return Err(describe(&error, path)),
        }
        self.session
            .create_dir(path)
            .await
            .map_err(|error| describe(&error, path))
    }

    /// Sets POSIX permission bits (`0o0000..=0o7777`) on `path` via SFTP `setstat`.
    ///
    /// # Errors
    ///
    /// Returns [`BrowseFailure::Refused`] for out-of-range modes, or another
    /// [`BrowseFailure`] on permission, missing-path, or transport errors.
    pub async fn set_permissions(&self, path: &str, mode: u32) -> Result<(), BrowseFailure> {
        validate_non_empty_path(path, "remote path")?;
        if mode > 0o7777 {
            return Err(BrowseFailure::Refused {
                reason: format!("invalid permission mode: {mode:o}"),
            });
        }
        let attrs = FileAttributes {
            permissions: Some(mode),
            ..FileAttributes::empty()
        };
        self.session
            .set_metadata(path, attrs)
            .await
            .map_err(|error| describe(&error, path))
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
    let mut lister: Option<RawSftpSession> = None;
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
                let response = match answer(&mut session, &mut lister, &commands, request).await {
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
    if let Some(lister) = lister {
        let _ = lister.close_session();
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
    lister: &mut Option<RawSftpSession>,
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
                Ok(home) => read_directory(sftp, lister, commands, home)
                    .await
                    .map(Answer::Listed),
                Err(failure) => Err(failure),
            }
        }
        BrowseRequest::List { path, .. } => {
            let sftp = open_session(session, commands).await?;
            read_directory(sftp, lister, commands, path)
                .await
                .map(Answer::Listed)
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
        BrowseRequest::SetPermissions {
            paths,
            mode,
            recursive,
            ..
        } => {
            let sftp = open_session(session, commands).await?;
            Ok(Answer::Changed(
                set_permissions(sftp, paths, mode, recursive).await,
            ))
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
        *lister = None;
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

/// Changes POSIX permissions on remote entries, and on each directory's contents when
/// `recursive` is set.
///
/// Every path that was reached is reported: a directory whose contents could not be
/// read, and each entry whose `setstat` the server refused, keep their own reason so a
/// partly applied batch is visible instead of being reported as done.
async fn set_permissions(
    session: &SftpSession,
    paths: Vec<String>,
    mode: u32,
    recursive: bool,
) -> MutationOutcome {
    let action = MutationAction::SetPermissions {
        paths: paths.clone(),
        mode,
        recursive,
    };
    if mode > 0o7777 {
        return MutationOutcome::refused(
            action,
            BrowseFailure::Refused {
                reason: format!("invalid permission mode: {mode:o}"),
            },
        );
    }
    let mut steps = Vec::new();
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    for path in paths {
        if recursive {
            let (found, mut failures) = permission_targets(session, path).await;
            steps.append(&mut failures);
            targets.extend(found);
        } else {
            targets.push(path);
        }
    }
    for target in targets {
        if !seen.insert(target.clone()) {
            continue;
        }
        let attrs = FileAttributes {
            permissions: Some(mode),
            ..FileAttributes::empty()
        };
        match session.set_metadata(&target, attrs).await {
            Ok(()) => steps.push(MutationStep::done(target, None)),
            Err(error) => steps.push(MutationStep::failed(
                target.clone(),
                None,
                describe(&error, &target),
            )),
        }
    }
    if steps.is_empty() {
        steps.push(MutationStep::failed(
            action.target().to_owned(),
            None,
            BrowseFailure::Refused {
                reason: "no path was reached".to_owned(),
            },
        ));
    }
    MutationOutcome::new(action, steps)
}

/// The paths a recursive permissions change reaches, parents before children, plus the
/// directories whose contents the server would not list.
async fn permission_targets(
    session: &SftpSession,
    root: String,
) -> (Vec<String>, Vec<MutationStep>) {
    let mut targets = Vec::new();
    let mut steps = Vec::new();
    let mut pending = vec![root];
    while let Some(path) = pending.pop() {
        let metadata = match session.symlink_metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) => {
                steps.push(MutationStep::failed(
                    path.clone(),
                    None,
                    describe(&error, &path),
                ));
                continue;
            }
        };
        let kind = kind_of(&metadata);
        if kind == FileKind::Symlink {
            // A recursive change must not follow a link out of the tree it was asked for.
            continue;
        }
        if !kind.is_directory() {
            targets.push(path);
            continue;
        }
        match session.read_dir(&path).await {
            Ok(children) => {
                targets.push(path.clone());
                for child in children {
                    let name = child.file_name();
                    if !is_single_name(&name) {
                        continue;
                    }
                    pending.push(join_path(&path, &name));
                }
            }
            Err(error) => steps.push(MutationStep::failed(
                path.clone(),
                Some(kind),
                describe(&error, &path),
            )),
        }
    }
    (targets, steps)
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
fn kind_of(metadata: &FileAttributes) -> FileKind {
    match metadata.file_type() {
        FileType::Dir => FileKind::Directory,
        FileType::File => FileKind::File,
        FileType::Symlink => FileKind::Symlink,
        FileType::Other => FileKind::Other,
    }
}

/// Opens one SFTP subsystem channel over `commands` via [`Command::Sftp`].
async fn open_sftp_channel(
    commands: &UnboundedSender<Command>,
) -> Result<russh::Channel<russh::client::Msg>, BrowseFailure> {
    let (reply, answer) = oneshot::channel();
    if commands.send(Command::Sftp(reply)).is_err() {
        return Err(BrowseFailure::ConnectionLost {
            reason: "the SSH connection is no longer open".to_owned(),
        });
    }
    answer
        .await
        .map_err(|_| BrowseFailure::ConnectionLost {
            reason: "the SSH connection ended before the channel was opened".to_owned(),
        })?
        .map_err(|failure| match failure {
            ChannelFailure::Unavailable { reason } => BrowseFailure::Unavailable { reason },
            ChannelFailure::Lost { reason } => BrowseFailure::ConnectionLost { reason },
        })
}

/// Opens a raw SFTP subsystem session over `commands` via [`Command::Sftp`].
async fn open_raw_session(
    commands: &UnboundedSender<Command>,
) -> Result<SftpSession, BrowseFailure> {
    let channel = open_sftp_channel(commands).await?;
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

/// Opens a raw SFTP session used only to read directory listings with their longnames.
async fn open_lister(commands: &UnboundedSender<Command>) -> Result<RawSftpSession, BrowseFailure> {
    let channel = open_sftp_channel(commands).await?;
    let config = Config {
        request_timeout_secs: REQUEST_TIMEOUT_SECS,
        ..Config::default()
    };
    let raw = RawSftpSession::new_with_config(channel.into_stream(), config);
    raw.init().await.map_err(|error| describe(&error, ""))?;
    Ok(raw)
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
///
/// The listing prefers a raw SFTP `readdir` so the owner and group names carried in the
/// server's longname reach the entry. A server without room for that second channel
/// still lists through the high-level session, where only the numeric attributes remain.
async fn read_directory(
    session: &mut SftpSession,
    lister: &mut Option<RawSftpSession>,
    commands: &UnboundedSender<Command>,
    path: String,
) -> Result<DirectoryListing, BrowseFailure> {
    let listed = match read_entries_raw(lister, commands, &path).await {
        Some(result) => result,
        None => read_entries_high_level(session, &path).await,
    };
    let mut entries: Vec<DirEntry> = match listed {
        Ok(entries) => entries,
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

/// Lists one directory through the high-level session, where only the attributes are
/// available (no longname names).
async fn read_entries_high_level(
    session: &SftpSession,
    path: &str,
) -> Result<Vec<DirEntry>, SftpError> {
    let read_dir = session.read_dir(path).await?;
    Ok(read_dir
        .filter_map(|entry| {
            let name = entry.file_name();
            let metadata = entry.metadata();
            entry_from_attrs(name, &metadata, None)
        })
        .collect())
}

/// Lists one directory through a raw SFTP session, keeping each entry's longname.
///
/// Returns `None` when the extra channel cannot be opened, so the caller can fall back
/// to the high-level session instead of failing a listing the connection still serves.
async fn read_entries_raw(
    lister: &mut Option<RawSftpSession>,
    commands: &UnboundedSender<Command>,
    path: &str,
) -> Option<Result<Vec<DirEntry>, SftpError>> {
    if lister.is_none() {
        match open_lister(commands).await {
            Ok(raw) => *lister = Some(raw),
            Err(_) => return None,
        }
    }
    let raw = lister.as_ref()?;
    Some(read_entries_raw_with(raw, path).await)
}

async fn read_entries_raw_with(
    raw: &RawSftpSession,
    path: &str,
) -> Result<Vec<DirEntry>, SftpError> {
    let handle = raw.opendir(path).await?;
    let mut entries = Vec::new();
    let result = loop {
        match raw.readdir(handle.handle.as_str()).await {
            Ok(name) => {
                for file in name.files {
                    if let Some(entry) =
                        entry_from_attrs(file.filename, &file.attrs, Some(&file.longname))
                    {
                        entries.push(entry);
                    }
                }
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => {
                break Ok(entries);
            }
            Err(error) => break Err(error),
        }
    };
    let _ = raw.close(handle.handle).await;
    result
}

/// Builds a directory entry from SFTP attributes and, when the raw listing carried one,
/// the server's longname.
fn entry_from_attrs(
    name: String,
    attrs: &FileAttributes,
    longname: Option<&str>,
) -> Option<DirEntry> {
    let kind = kind_of(attrs);
    let size = match kind {
        FileKind::Directory => None,
        _ => attrs.size,
    };
    let (owner, group) = owner_group_from(attrs, longname);
    DirEntry::new(name, kind, size).map(|entry| {
        entry
            .with_modified(attrs.mtime.map(u64::from))
            .with_permissions(attrs.permissions)
            .with_owner_group(owner, group)
    })
}

/// The owner and group of one entry: the attributes' own names first, then the names a
/// POSIX longname carries, then the numeric ids the server reported. Nothing is invented:
/// a server that reports none of them leaves both empty for the view to draw as `—`.
fn owner_group_from(
    attrs: &FileAttributes,
    longname: Option<&str>,
) -> (Option<String>, Option<String>) {
    let (long_owner, long_group) = longname
        .map(DirEntry::parse_longname_owner_group)
        .unwrap_or((None, None));
    let owner = attrs
        .user
        .clone()
        .filter(|user| !user.is_empty())
        .or(long_owner)
        .or_else(|| attrs.uid.map(|uid| uid.to_string()));
    let group = attrs
        .group
        .clone()
        .filter(|group| !group.is_empty())
        .or(long_group)
        .or_else(|| attrs.gid.map(|gid| gid.to_string()));
    (owner, group)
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
    fn delete_guard_and_path_validation_protect_parent_and_root_paths() {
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
            !has_failed_below(&steps, "/home/deploy/sub/locked.txt"),
            "an item in another subtree does not block"
        );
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

        // Owner and group come from the attributes first, then the longname, then the ids.
        let mut attrs = FileAttributes {
            size: Some(12),
            uid: Some(1000),
            gid: Some(100),
            permissions: Some(0o100644),
            mtime: Some(1_700_000_000),
            ..FileAttributes::empty()
        };
        assert_eq!(
            owner_group_from(&attrs, None),
            (Some("1000".to_owned()), Some("100".to_owned())),
            "numeric attributes are shown when no names were reported"
        );
        assert_eq!(
            owner_group_from(
                &attrs,
                Some("-rw-r--r-- 1 alice staff 12 Jan 1 12:00 notes.txt")
            ),
            (Some("alice".to_owned()), Some("staff".to_owned())),
            "a POSIX longname names the accounts"
        );
        attrs.user = Some("deploy".to_owned());
        attrs.group = Some("ops".to_owned());
        assert_eq!(
            owner_group_from(
                &attrs,
                Some("-rw-r--r-- 1 alice staff 12 Jan 1 12:00 notes.txt")
            ),
            (Some("deploy".to_owned()), Some("ops".to_owned())),
            "the attributes' own names win over the longname"
        );
        let entry = entry_from_attrs(
            "notes.txt".to_owned(),
            &attrs,
            Some("-rw-r--r-- 1 deploy ops 12 Jan 1 12:00 notes.txt"),
        )
        .expect("a valid entry");
        assert_eq!(entry.owner(), Some("deploy"));
        assert_eq!(entry.group(), Some("ops"));
        assert_eq!(entry.permissions(), Some(0o644));
        assert_eq!(entry.size(), Some(12));
        let bare = FileAttributes {
            permissions: Some(0o100644),
            ..FileAttributes::empty()
        };
        let entry = entry_from_attrs("bare".to_owned(), &bare, None).expect("a valid entry");
        assert_eq!(entry.owner(), None);
        assert_eq!(entry.owner_display(), "—");
        assert_eq!(entry.group_display(), "—");

        // A recursive chmod says it reaches the directory's contents.
        assert!(
            MutationAction::SetPermissions {
                paths: vec!["/tmp/tree".to_owned(), "/tmp/file".to_owned()],
                mode: 0o750,
                recursive: true,
            }
            .is_recursive()
        );
        assert!(
            !MutationAction::SetPermissions {
                paths: vec!["/tmp/tree".to_owned()],
                mode: 0o750,
                recursive: false,
            }
            .is_recursive()
        );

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
}
