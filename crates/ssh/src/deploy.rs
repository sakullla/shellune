//! Safe, idempotent one-click SSH public key deployment (`ssh-copy-id`, R6).
//!
//! Deploys a single validated OpenSSH public key line onto a remote host over an
//! already-authenticated [`SharedSshTransport`] using a multiplexed SFTP subsystem
//! channel (never touching the interactive PTY or leaking credentials):
//!
//! 1. Validates and normalizes the public key line (rejecting empty, comment,
//!    multi-line, NUL, or malformed entries) via [`crate::keys::parse_authorized_key`].
//! 2. Resolves the remote account's home directory via SFTP `canonicalize(".")`.
//! 3. Ensures `~/.ssh` exists with mode `0o700` and inspects `~/.ssh/authorized_keys`.
//! 4. Deduplicates idempotently by `(algorithm, key_blob)` — if already present,
//!    ensures `0o600` permissions and returns [`DeployKeyOutcome::AlreadyPresent`]
//!    without writing duplicate lines.
//! 5. Appends the normalized line while preserving all existing bytes and line-ending
//!    style (LF/CRLF), writing to a unique `0o600` temporary file inside `~/.ssh`
//!    first and safely replacing `authorized_keys` (preferring atomic `rename`, with
//!    a validated `WRITE | TRUNCATE` + `0o600` fallback for SFTP v3 servers that
//!    reject overwriting renames). Failures clean up the temp file and never leave
//!    the original `authorized_keys` truncated or corrupted.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, StatusCode};
use shellune_core::{BrowseFailure, join_path};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::chain::{ChainEvent, ChainRequest, ChainSession};
use crate::error::{ChainFailure, ConnectError, ProxyStage};
use crate::keys::{self, ParsedAuthorizedKey};
use crate::session::{ConnectRequest, RemoteEvent, RemoteSession, SharedSshTransport};

/// Required POSIX directory mode for `~/.ssh` (`rwx------`).
pub const SSH_DIR_MODE: u32 = 0o700;

/// Required POSIX file mode for `~/.ssh/authorized_keys` (`rw-------`).
pub const AUTHORIZED_KEYS_MODE: u32 = 0o600;

/// Maximum remote `authorized_keys` size accepted before refusing to load into memory (2 MiB).
pub const MAX_AUTHORIZED_KEYS_BYTES: usize = 2 * 1024 * 1024;

/// I/O chunk size for SFTP reads and writes (64 KiB).
const IO_CHUNK_BYTES: usize = 64 * 1024;

/// Polling cadence while awaiting a non-destructive verification handshake.
const VERIFY_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// Result of deploying a public key via [`deploy_public_key`] (R6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeployKeyOutcome {
    /// The public key was appended to `~/.ssh/authorized_keys` (creating `~/.ssh`
    /// and/or `authorized_keys` when absent) with `0o700` / `0o600` permissions.
    Deployed {
        /// Canonical remote path of the updated `authorized_keys` file.
        authorized_keys_path: String,
        /// SHA-256 fingerprint (`SHA256:...`) of the deployed key.
        fingerprint: String,
        /// Wire algorithm name (e.g. `ssh-ed25519`).
        algorithm: String,
    },
    /// A key with the same `(algorithm, key_blob)` was already present in
    /// `~/.ssh/authorized_keys`; no duplicate line was written.
    AlreadyPresent {
        /// Canonical remote path of the inspected `authorized_keys` file.
        authorized_keys_path: String,
        /// SHA-256 fingerprint (`SHA256:...`) of the key.
        fingerprint: String,
        /// Wire algorithm name (e.g. `ssh-ed25519`).
        algorithm: String,
    },
}

impl DeployKeyOutcome {
    /// Whether this call wrote a new entry to `authorized_keys`.
    #[must_use]
    pub const fn is_deployed(&self) -> bool {
        matches!(self, Self::Deployed { .. })
    }

    /// Whether the key was already present and skipped idempotently.
    #[must_use]
    pub const fn is_already_present(&self) -> bool {
        matches!(self, Self::AlreadyPresent { .. })
    }

    /// Canonical remote path of `authorized_keys`.
    #[must_use]
    pub fn authorized_keys_path(&self) -> &str {
        match self {
            Self::Deployed {
                authorized_keys_path,
                ..
            }
            | Self::AlreadyPresent {
                authorized_keys_path,
                ..
            } => authorized_keys_path,
        }
    }

    /// SHA-256 fingerprint of the public key.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        match self {
            Self::Deployed { fingerprint, .. } | Self::AlreadyPresent { fingerprint, .. } => {
                fingerprint
            }
        }
    }

    /// Wire algorithm name of the public key.
    #[must_use]
    pub fn algorithm(&self) -> &str {
        match self {
            Self::Deployed { algorithm, .. } | Self::AlreadyPresent { algorithm, .. } => algorithm,
        }
    }
}

/// Why deploying or verifying an SSH public key failed (R6).
///
/// Every variant carries public operational context only — never private keys,
/// passwords, or passphrases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeployKeyError {
    /// Authenticating to the remote host (before deployment or during post-deploy
    /// verification) failed.
    AuthFailed {
        /// Public failure summary from the SSH transport.
        reason: String,
    },
    /// The remote account lacked permission to inspect, create, chmod, or update
    /// `~/.ssh` or `~/.ssh/authorized_keys`.
    PermissionDenied {
        /// Remote path where access was denied.
        path: String,
        /// Diagnostic detail reported by the server.
        reason: String,
    },
    /// The remote home filesystem refused writes because it is mounted read-only.
    ReadOnlyFilesystem {
        /// Remote path where writing was refused.
        path: String,
        /// Diagnostic detail reported by the server.
        reason: String,
    },
    /// The remote server does not expose a usable SFTP subsystem (e.g. SFTP disabled
    /// or restricted non-POSIX appliance shell).
    SftpUnavailable {
        /// Diagnostic detail from the SSH/SFTP handshake.
        reason: String,
    },
    /// The supplied public key string is empty, multi-line, malformed, or unsupported.
    InvalidKey {
        /// Why the public key line was rejected.
        reason: String,
    },
    /// Deployment was cancelled by the caller before completion.
    Cancelled,
    /// Another transport or SFTP I/O failure occurred (connection drop, timeout, or
    /// unexpected remote refusal).
    Io {
        /// Diagnostic detail from the transport or SFTP layer.
        reason: String,
    },
}

impl DeployKeyError {
    /// Maps a [`ConnectError`] from an initial connect or post-deploy verification
    /// attempt into a [`DeployKeyError`] without exposing any credentials.
    #[must_use]
    pub fn from_connect_error(error: &ConnectError) -> Self {
        match error {
            ConnectError::AuthRejected
            | ConnectError::PostQuantumKeyRejected { .. }
            | ConnectError::AuthChallengeCancelled
            | ConnectError::AuthChallengeTimedOut
            | ConnectError::KeyUnreadable { .. }
            | ConnectError::KeyEncrypted { .. }
            | ConnectError::KeyDecryptFailed { .. }
            | ConnectError::KeyInvalid { .. }
            | ConnectError::AgentUnavailable { .. }
            | ConnectError::AgentHasNoIdentity { .. }
            | ConnectError::AgentSignFailed { .. }
            | ConnectError::AgentIdentityRejected { .. }
            | ConnectError::Proxy {
                stage: ProxyStage::Auth,
                ..
            } => Self::AuthFailed {
                reason: error.to_string(),
            },
            _ => Self::Io {
                reason: error.to_string(),
            },
        }
    }

    /// Maps a [`ChainFailure`] from a multi-hop connect or verification attempt into
    /// a [`DeployKeyError`].
    #[must_use]
    pub fn from_chain_failure(failure: &ChainFailure) -> Self {
        match failure {
            ChainFailure::Cancelled { .. } => Self::Cancelled,
            ChainFailure::Hop { error, .. } => Self::from_connect_error(error),
            ChainFailure::NotDialed { message, .. } => Self::Io {
                reason: message.clone(),
            },
            ChainFailure::ProxyNotConfirmed { .. } => Self::Cancelled,
        }
    }
}

impl fmt::Display for DeployKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFailed { reason } => write!(formatter, "authentication failed: {reason}"),
            Self::PermissionDenied { path, reason } => {
                if reason.is_empty() {
                    write!(formatter, "permission denied for {path}")
                } else {
                    write!(formatter, "permission denied for {path}: {reason}")
                }
            }
            Self::ReadOnlyFilesystem { path, reason } => {
                if reason.is_empty() {
                    write!(formatter, "read-only filesystem at {path}")
                } else {
                    write!(formatter, "read-only filesystem at {path}: {reason}")
                }
            }
            Self::SftpUnavailable { reason } => {
                write!(formatter, "SFTP subsystem is unavailable: {reason}")
            }
            Self::InvalidKey { reason } => write!(formatter, "invalid SSH public key: {reason}"),
            Self::Cancelled => formatter.write_str("public key deployment was cancelled"),
            Self::Io { reason } => write!(formatter, "SSH/SFTP I/O error: {reason}"),
        }
    }
}

impl std::error::Error for DeployKeyError {}

/// Safely and idempotently deploys `authorized_key` into `~/.ssh/authorized_keys` over
/// an already-authenticated [`SharedSshTransport`] (R6).
///
/// The caller may set `cancel` to `true` from another thread/task to abort promptly;
/// cancellation or any mid-flight SFTP error cleans up any temporary file and leaves
/// any pre-existing `authorized_keys` untouched.
///
/// # Errors
///
/// Returns a [`DeployKeyError`] distinguishing invalid keys, cancellation, unavailable
/// SFTP, permission errors, read-only filesystems, authentication errors, and other I/O
/// failures.
pub async fn deploy_public_key(
    transport: &SharedSshTransport,
    authorized_key: &str,
    cancel: &AtomicBool,
) -> Result<DeployKeyOutcome, DeployKeyError> {
    check_cancelled(cancel)?;
    let parsed = validate_key_line(authorized_key)?;
    check_cancelled(cancel)?;

    let sftp = transport
        .open_sftp()
        .await
        .map_err(|failure| classify_browse_failure(&failure))?;

    let result = deploy_over_sftp(sftp.session(), &parsed, cancel).await;
    let _ = sftp.close().await;
    result
}

/// Performs a non-destructive direct SSH handshake (`without_shell()`) to verify that
/// a newly deployed private key authenticates cleanly without prompting (R6).
///
/// # Errors
///
/// Returns [`DeployKeyError::AuthFailed`] if the server rejects the key or asks for an
/// interactive challenge, [`DeployKeyError::Cancelled`] if cancelled, or
/// [`DeployKeyError::Io`] on transport/host-key failure.
pub async fn verify_deployed_key_direct(
    request: ConnectRequest,
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    let mut session = RemoteSession::connect(request.without_shell());
    loop {
        if cancel.load(Ordering::SeqCst) {
            session.close();
            return Err(DeployKeyError::Cancelled);
        }
        for event in session.drain() {
            match event {
                RemoteEvent::Connected => {
                    session.close();
                    return Ok(());
                }
                RemoteEvent::Failed(error) => {
                    session.close();
                    return Err(DeployKeyError::from_connect_error(&error));
                }
                RemoteEvent::AuthChallenge(_) => {
                    session.close();
                    return Err(DeployKeyError::AuthFailed {
                        reason: "server requested interactive authentication instead of accepting the deployed key".to_owned(),
                    });
                }
                RemoteEvent::HostKeyPrompt(_) => {
                    session.close();
                    return Err(DeployKeyError::Io {
                        reason: "server presented an untrusted host key during verification"
                            .to_owned(),
                    });
                }
                RemoteEvent::Data(_)
                | RemoteEvent::Exited { .. }
                | RemoteEvent::X11(_)
                | RemoteEvent::AgentForward(_)
                | RemoteEvent::Platform(_) => {}
            }
        }
        tokio::time::sleep(VERIFY_POLL_INTERVAL).await;
    }
}

/// Performs a non-destructive multi-hop SSH handshake (`without_shell()`) to verify
/// that a newly deployed private key authenticates cleanly through a jump chain (R6).
///
/// # Errors
///
/// Returns [`DeployKeyError::AuthFailed`] if the server rejects the key or asks for an
/// interactive challenge, [`DeployKeyError::Cancelled`] if cancelled, or
/// [`DeployKeyError::Io`] on transport/host-key failure.
pub async fn verify_deployed_key_chain(
    request: ChainRequest,
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    let mut session = ChainSession::connect(request.without_shell());
    loop {
        if cancel.load(Ordering::SeqCst) {
            session.close();
            return Err(DeployKeyError::Cancelled);
        }
        for event in session.drain() {
            match event {
                ChainEvent::Connected { .. } => {
                    session.close();
                    return Ok(());
                }
                ChainEvent::Failed(failure) => {
                    session.close();
                    return Err(DeployKeyError::from_chain_failure(&failure));
                }
                ChainEvent::AuthChallenge { .. } => {
                    session.close();
                    return Err(DeployKeyError::AuthFailed {
                        reason: "server requested interactive authentication instead of accepting the deployed key".to_owned(),
                    });
                }
                ChainEvent::HostKeyPrompt { .. } => {
                    session.close();
                    return Err(DeployKeyError::Io {
                        reason: "server presented an untrusted host key during verification"
                            .to_owned(),
                    });
                }
                ChainEvent::ProxyConfirmation { .. } => {
                    session.close();
                    return Err(DeployKeyError::Cancelled);
                }
                ChainEvent::HopStarted(_)
                | ChainEvent::HopReady(_)
                | ChainEvent::Data(_)
                | ChainEvent::Exited { .. }
                | ChainEvent::X11 { .. }
                | ChainEvent::AgentForward { .. }
                | ChainEvent::Platform(_) => {}
            }
        }
        tokio::time::sleep(VERIFY_POLL_INTERVAL).await;
    }
}

struct ExistingAuthorizedKeys {
    bytes: Vec<u8>,
    permissions: Option<u32>,
    is_symlink: bool,
}

async fn deploy_over_sftp(
    session: &SftpSession,
    parsed: &ParsedAuthorizedKey,
    cancel: &AtomicBool,
) -> Result<DeployKeyOutcome, DeployKeyError> {
    check_cancelled(cancel)?;
    let home = session
        .canonicalize(".")
        .await
        .map_err(|error| classify_sftp_error(&error, "."))?;
    if home.trim().is_empty() {
        return Err(DeployKeyError::SftpUnavailable {
            reason: "the remote SFTP server returned an empty home directory path".to_owned(),
        });
    }
    check_cancelled(cancel)?;

    let ssh_dir = join_path(&home, ".ssh");
    let auth_keys_path = join_path(&ssh_dir, "authorized_keys");

    ensure_ssh_dir(session, &ssh_dir, cancel).await?;
    let existing = read_existing_authorized_keys(session, &auth_keys_path, cancel).await?;
    check_cancelled(cancel)?;

    if let Some(ref current) = existing
        && contains_key_identity(&current.bytes, &parsed.algorithm, &parsed.key_blob)
    {
        if !current.is_symlink
            && let Some(target_mode) = tightened_existing_authorized_keys_mode(current.permissions)
        {
            set_mode(session, &auth_keys_path, target_mode).await?;
        }
        return Ok(DeployKeyOutcome::AlreadyPresent {
            authorized_keys_path: auth_keys_path,
            fingerprint: parsed.fingerprint.clone(),
            algorithm: parsed.algorithm.clone(),
        });
    }

    let new_bytes = append_authorized_key_bytes(
        existing.as_ref().map(|item| item.bytes.as_slice()),
        &parsed.normalized_line,
    );
    write_temp_and_replace(
        session,
        &ssh_dir,
        &auth_keys_path,
        existing.as_ref(),
        &new_bytes,
        cancel,
    )
    .await?;

    Ok(DeployKeyOutcome::Deployed {
        authorized_keys_path: auth_keys_path,
        fingerprint: parsed.fingerprint.clone(),
        algorithm: parsed.algorithm.clone(),
    })
}

fn validate_key_line(authorized_key: &str) -> Result<ParsedAuthorizedKey, DeployKeyError> {
    keys::parse_authorized_key(authorized_key)
        .map_err(|reason| DeployKeyError::InvalidKey { reason })
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), DeployKeyError> {
    if cancel.load(Ordering::SeqCst) {
        Err(DeployKeyError::Cancelled)
    } else {
        Ok(())
    }
}

async fn ensure_ssh_dir(
    session: &SftpSession,
    ssh_dir: &str,
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    match session.symlink_metadata(ssh_dir).await {
        Ok(meta) => {
            let effective = if meta.file_type() == FileType::Symlink {
                session
                    .metadata(ssh_dir)
                    .await
                    .map_err(|error| classify_sftp_error(&error, ssh_dir))?
            } else {
                meta
            };
            if !effective.is_dir() {
                return Err(DeployKeyError::Io {
                    reason: format!("{ssh_dir} exists and is not a directory"),
                });
            }
            if let Some(raw_mode) = effective.permissions {
                let mode = raw_mode & 0o7777;
                // Never grant owner write (0o200) to an existing read-only ~/.ssh directory
                // (e.g. 0o500); only tighten writable directories that carry overly permissive
                // or special mode bits.
                if (mode & 0o200) != 0 && mode != SSH_DIR_MODE {
                    set_mode(session, ssh_dir, SSH_DIR_MODE).await?;
                }
            }
            Ok(())
        }
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            session
                .create_dir(ssh_dir)
                .await
                .map_err(|error| classify_sftp_error(&error, ssh_dir))?;
            set_mode(session, ssh_dir, SSH_DIR_MODE).await
        }
        Err(error) => Err(classify_sftp_error(&error, ssh_dir)),
    }
}

async fn read_existing_authorized_keys(
    session: &SftpSession,
    path: &str,
    cancel: &AtomicBool,
) -> Result<Option<ExistingAuthorizedKeys>, DeployKeyError> {
    check_cancelled(cancel)?;
    let link_meta = match session.symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            return Ok(None);
        }
        Err(error) => return Err(classify_sftp_error(&error, path)),
    };

    let is_symlink = link_meta.file_type() == FileType::Symlink;
    let target_meta = if is_symlink {
        session
            .metadata(path)
            .await
            .map_err(|error| classify_sftp_error(&error, path))?
    } else {
        link_meta
    };
    if target_meta.is_dir() {
        return Err(DeployKeyError::Io {
            reason: format!("{path} is a directory"),
        });
    }
    if target_meta.file_type() != FileType::File && target_meta.permissions.is_some() {
        return Err(DeployKeyError::Io {
            reason: format!("{path} is not a regular file"),
        });
    }
    if let Some(size) = target_meta.size
        && size > MAX_AUTHORIZED_KEYS_BYTES as u64
    {
        return Err(DeployKeyError::Io {
            reason: format!(
                "{path} ({size} bytes) exceeds the {MAX_AUTHORIZED_KEYS_BYTES}-byte safety limit"
            ),
        });
    }

    let mut remote = session
        .open(path)
        .await
        .map_err(|error| classify_sftp_error(&error, path))?;
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; IO_CHUNK_BYTES];
    loop {
        check_cancelled(cancel)?;
        let read = remote
            .read(&mut chunk)
            .await
            .map_err(|error| classify_io_error(&error, path))?;
        if read == 0 {
            break;
        }
        if bytes.len().saturating_add(read) > MAX_AUTHORIZED_KEYS_BYTES {
            return Err(DeployKeyError::Io {
                reason: format!(
                    "{path} exceeded the {MAX_AUTHORIZED_KEYS_BYTES}-byte safety limit while reading"
                ),
            });
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    drop(remote);

    if bytes.contains(&0) {
        return Err(DeployKeyError::Io {
            reason: format!("{path} appears to contain binary NUL bytes"),
        });
    }

    Ok(Some(ExistingAuthorizedKeys {
        bytes,
        permissions: target_meta.permissions,
        is_symlink,
    }))
}

fn contains_key_identity(bytes: &[u8], algorithm: &str, key_blob: &str) -> bool {
    for raw_line in bytes.split(|&byte| byte == b'\n') {
        let stripped = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let line = String::from_utf8_lossy(stripped);
        if let Some((existing_alg, existing_blob)) = keys::extract_authorized_key_identity(&line)
            && existing_alg == algorithm
            && existing_blob == key_blob
        {
            return true;
        }
    }
    false
}

fn detect_newline_bytes(bytes: &[u8]) -> &'static [u8] {
    let mut crlf_count = 0usize;
    let mut lf_only_count = 0usize;
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            if idx > 0 && bytes[idx - 1] == b'\r' {
                crlf_count += 1;
            } else {
                lf_only_count += 1;
            }
        }
    }
    if crlf_count > 0 && crlf_count >= lf_only_count {
        b"\r\n"
    } else {
        b"\n"
    }
}

fn append_authorized_key_bytes(existing: Option<&[u8]>, normalized_line: &str) -> Vec<u8> {
    match existing {
        None | Some([]) => {
            let mut out = Vec::with_capacity(normalized_line.len() + 1);
            out.extend_from_slice(normalized_line.as_bytes());
            out.push(b'\n');
            out
        }
        Some(prev) => {
            let newline = detect_newline_bytes(prev);
            let needs_separator = !prev.ends_with(b"\n");
            let mut out = Vec::with_capacity(
                prev.len()
                    + normalized_line.len()
                    + newline.len() * if needs_separator { 2 } else { 1 },
            );
            out.extend_from_slice(prev);
            if needs_separator {
                out.extend_from_slice(newline);
            }
            out.extend_from_slice(normalized_line.as_bytes());
            out.extend_from_slice(newline);
            out
        }
    }
}

async fn write_temp_and_replace(
    session: &SftpSession,
    ssh_dir: &str,
    auth_keys_path: &str,
    existing: Option<&ExistingAuthorizedKeys>,
    new_bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    let temp_name = format!(
        ".authorized_keys.shellune.{}.tmp",
        uuid::Uuid::new_v4().simple()
    );
    let temp_path = join_path(ssh_dir, &temp_name);

    // Step 1: Write full content to a private temp file and enforce 0o600 before
    // touching `authorized_keys`. Any failure here leaves the original file untouched.
    if let Err(error) = write_new_file_with_mode(session, &temp_path, new_bytes, cancel).await {
        let _ = session.remove_file(&temp_path).await;
        return Err(error);
    }

    // Verify the staged temp file has the exact expected byte length before swap.
    match session.metadata(&temp_path).await {
        Ok(meta) if meta.size.is_some_and(|size| size != new_bytes.len() as u64) => {
            let _ = session.remove_file(&temp_path).await;
            return Err(DeployKeyError::Io {
                reason: format!(
                    "staged temporary file {temp_path} size mismatch before replacing {auth_keys_path}"
                ),
            });
        }
        Err(error) => {
            let _ = session.remove_file(&temp_path).await;
            return Err(classify_sftp_error(&error, &temp_path));
        }
        Ok(_) => {}
    }

    if cancel.load(Ordering::SeqCst) {
        let _ = session.remove_file(&temp_path).await;
        return Err(DeployKeyError::Cancelled);
    }

    // Step 2: Preserve symlinks in place; for regular files or missing targets,
    // attempt atomic rename first and fall back safely when SFTP v3 refuses
    // overwriting renames.
    if existing.is_some_and(|item| item.is_symlink) {
        let result =
            overwrite_existing_in_place(session, auth_keys_path, existing, new_bytes, cancel).await;
        let _ = session.remove_file(&temp_path).await;
        return result;
    }

    match session.rename(&temp_path, auth_keys_path).await {
        Ok(()) => {
            ensure_authorized_keys_mode(session, auth_keys_path).await?;
            Ok(())
        }
        Err(rename_error) => {
            let classified = classify_sftp_error(&rename_error, auth_keys_path);
            let can_fallback = existing.is_some()
                && matches!(
                    rename_error,
                    SftpError::Status(ref status)
                        if matches!(status.status_code, StatusCode::Failure | StatusCode::OpUnsupported)
                )
                && !matches!(
                    classified,
                    DeployKeyError::PermissionDenied { .. }
                        | DeployKeyError::ReadOnlyFilesystem { .. }
                );
            if !can_fallback {
                let _ = session.remove_file(&temp_path).await;
                return Err(classified);
            }
            let result =
                overwrite_existing_in_place(session, auth_keys_path, existing, new_bytes, cancel)
                    .await;
            let _ = session.remove_file(&temp_path).await;
            result
        }
    }
}

async fn write_new_file_with_mode(
    session: &SftpSession,
    path: &str,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    let attrs = FileAttributes {
        permissions: Some(AUTHORIZED_KEYS_MODE),
        ..FileAttributes::empty()
    };
    let mut file = session
        .open_with_flags_and_attributes(
            path,
            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            attrs,
        )
        .await
        .map_err(|error| classify_sftp_error(&error, path))?;

    for chunk in bytes.chunks(IO_CHUNK_BYTES) {
        check_cancelled(cancel)?;
        file.write_all(chunk)
            .await
            .map_err(|error| classify_io_error(&error, path))?;
    }
    file.flush()
        .await
        .map_err(|error| classify_io_error(&error, path))?;
    file.shutdown()
        .await
        .map_err(|error| classify_io_error(&error, path))?;
    drop(file);

    set_mode(session, path, AUTHORIZED_KEYS_MODE).await
}

async fn overwrite_existing_in_place(
    session: &SftpSession,
    auth_keys_path: &str,
    existing: Option<&ExistingAuthorizedKeys>,
    new_bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<(), DeployKeyError> {
    check_cancelled(cancel)?;
    let mut file = session
        .open_with_flags(auth_keys_path, OpenFlags::WRITE | OpenFlags::TRUNCATE)
        .await
        .map_err(|error| classify_sftp_error(&error, auth_keys_path))?;

    let write_res: Result<(), DeployKeyError> = async {
        for chunk in new_bytes.chunks(IO_CHUNK_BYTES) {
            check_cancelled(cancel)?;
            file.write_all(chunk)
                .await
                .map_err(|error| classify_io_error(&error, auth_keys_path))?;
        }
        file.flush()
            .await
            .map_err(|error| classify_io_error(&error, auth_keys_path))?;
        file.shutdown()
            .await
            .map_err(|error| classify_io_error(&error, auth_keys_path))?;
        Ok(())
    }
    .await;
    drop(file);

    if let Err(error) = write_res {
        // Best-effort restoration of the original bytes if the fallback write failed partway.
        if let Some(prev) = existing
            && let Ok(mut restore) = session
                .open_with_flags(auth_keys_path, OpenFlags::WRITE | OpenFlags::TRUNCATE)
                .await
        {
            let _ = restore.write_all(&prev.bytes).await;
            let _ = restore.flush().await;
            let _ = restore.shutdown().await;
        }
        return Err(error);
    }

    ensure_authorized_keys_mode(session, auth_keys_path).await
}

/// Computes a tightened mode for an existing `authorized_keys` file during an
/// `AlreadyPresent` check, or `None` if the mode is already strictly private.
///
/// Accepts `0o600` and stricter owner-readable-only modes such as `0o400` without
/// calling `setstat` (avoiding both loosening read-only permissions and spurious
/// failures on read-only filesystems). When tightening a permissive read-only file
/// (e.g. `0o444`), preserves read-only semantics (`0o400`) instead of granting `0o200`.
fn tightened_existing_authorized_keys_mode(permissions: Option<u32>) -> Option<u32> {
    let mode = permissions? & 0o7777;
    // Already owner-readable with no group/other/exec/special bits (i.e. 0o400 or 0o600).
    if (mode & 0o7177) == 0 && (mode & 0o400) != 0 {
        return None;
    }
    if (mode & 0o200) != 0 {
        Some(AUTHORIZED_KEYS_MODE)
    } else {
        Some(0o400)
    }
}

async fn ensure_authorized_keys_mode(
    session: &SftpSession,
    auth_keys_path: &str,
) -> Result<(), DeployKeyError> {
    match session.metadata(auth_keys_path).await {
        Ok(meta) if meta.permissions.map(|m| m & 0o7777) == Some(AUTHORIZED_KEYS_MODE) => Ok(()),
        Ok(_) => set_mode(session, auth_keys_path, AUTHORIZED_KEYS_MODE).await,
        Err(error) => Err(classify_sftp_error(&error, auth_keys_path)),
    }
}

async fn set_mode(session: &SftpSession, path: &str, mode: u32) -> Result<(), DeployKeyError> {
    let attrs = FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::empty()
    };
    session
        .set_metadata(path, attrs)
        .await
        .map_err(|error| classify_sftp_error(&error, path))
}

fn is_read_only_filesystem_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("read-only")
        || lower.contains("read only")
        || lower.contains("readonly")
        || lower.contains("erofs")
        || lower.contains("write-protected")
        || lower.contains("write protected")
        || lower.contains("write_protect")
}

fn is_auth_failed_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("authentication failed")
        || lower.contains("not authenticated")
        || lower.contains("auth failed")
}

fn classify_browse_failure(failure: &BrowseFailure) -> DeployKeyError {
    match failure {
        BrowseFailure::Unavailable { reason } => DeployKeyError::SftpUnavailable {
            reason: reason.clone(),
        },
        BrowseFailure::PermissionDenied { path } => DeployKeyError::PermissionDenied {
            path: path.clone(),
            reason: "permission denied".to_owned(),
        },
        BrowseFailure::ConnectionLost { reason } => DeployKeyError::Io {
            reason: reason.clone(),
        },
        BrowseFailure::Refused { reason } => {
            if is_read_only_filesystem_message(reason) {
                DeployKeyError::ReadOnlyFilesystem {
                    path: String::new(),
                    reason: reason.clone(),
                }
            } else if is_auth_failed_message(reason) {
                DeployKeyError::AuthFailed {
                    reason: reason.clone(),
                }
            } else {
                DeployKeyError::Io {
                    reason: reason.clone(),
                }
            }
        }
        other => DeployKeyError::Io {
            reason: other.to_string(),
        },
    }
}

fn classify_sftp_error(error: &SftpError, path: &str) -> DeployKeyError {
    match error {
        SftpError::Status(status) => {
            let message = status.error_message.trim();
            if is_read_only_filesystem_message(message) {
                return DeployKeyError::ReadOnlyFilesystem {
                    path: path.to_owned(),
                    reason: message.to_owned(),
                };
            }
            if is_auth_failed_message(message) {
                return DeployKeyError::AuthFailed {
                    reason: message.to_owned(),
                };
            }
            match status.status_code {
                StatusCode::PermissionDenied => DeployKeyError::PermissionDenied {
                    path: path.to_owned(),
                    reason: message.to_owned(),
                },
                StatusCode::OpUnsupported => DeployKeyError::SftpUnavailable {
                    reason: if message.is_empty() {
                        format!("SFTP operation unsupported for {path}")
                    } else {
                        message.to_owned()
                    },
                },
                StatusCode::NoConnection | StatusCode::ConnectionLost => DeployKeyError::Io {
                    reason: if message.is_empty() {
                        status.status_code.to_string()
                    } else {
                        message.to_owned()
                    },
                },
                other => DeployKeyError::Io {
                    reason: if message.is_empty() {
                        format!("{path}: {other}")
                    } else {
                        format!("{path}: {message} ({other})")
                    },
                },
            }
        }
        SftpError::Timeout => DeployKeyError::Io {
            reason: "the server did not answer the SFTP request in time".to_owned(),
        },
        SftpError::IO(reason) | SftpError::Limited(reason) => {
            if is_read_only_filesystem_message(reason) {
                DeployKeyError::ReadOnlyFilesystem {
                    path: path.to_owned(),
                    reason: reason.clone(),
                }
            } else {
                DeployKeyError::Io {
                    reason: reason.clone(),
                }
            }
        }
        other => DeployKeyError::Io {
            reason: other.to_string(),
        },
    }
}

fn classify_io_error(error: &std::io::Error, path: &str) -> DeployKeyError {
    let message = error.to_string();
    if is_read_only_filesystem_message(&message) {
        return DeployKeyError::ReadOnlyFilesystem {
            path: path.to_owned(),
            reason: message,
        };
    }
    if error.kind() == std::io::ErrorKind::PermissionDenied
        || message.to_ascii_lowercase().contains("permission denied")
    {
        return DeployKeyError::PermissionDenied {
            path: path.to_owned(),
            reason: message,
        };
    }
    DeployKeyError::Io {
        reason: format!("{path}: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use russh::server::{self, Session as ServerSession};
    use russh::{Channel, ChannelId};
    use russh_sftp::protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode,
    };
    use russh_sftp::server::{Handler as SftpHandler, StatusReply};
    use shellune_core::AuthMethod;

    use super::*;
    use crate::hostkey::KnownHostKey;
    use crate::keys::{ManagedKeyKind, export_private_key, generate_with_comment, public_data};
    use crate::session::PtySize;

    #[derive(Clone, Debug)]
    enum Entry {
        Dir { mode: u32 },
        File { bytes: Vec<u8>, mode: u32 },
    }

    #[derive(Clone, Copy, Debug)]
    enum FaultMode {
        None,
        PermissionDeniedOnWrite,
        ReadOnlyViaPermissionDenied,
        ReadOnlyViaFailure,
        FailMidWriteOnTemp,
        PermissionDeniedOnFallbackOpen,
    }

    struct VirtualFs {
        home: String,
        entries: HashMap<String, Entry>,
        allow_overwrite_rename: bool,
        sftp_enabled: bool,
        fault: FaultMode,
        overwrite_rename_rejections: usize,
    }

    impl VirtualFs {
        fn new() -> Self {
            let mut entries = HashMap::new();
            entries.insert("/home/ops".to_owned(), Entry::Dir { mode: 0o755 });
            Self {
                home: "/home/ops".to_owned(),
                entries,
                allow_overwrite_rename: true,
                sftp_enabled: true,
                fault: FaultMode::None,
                overwrite_rename_rejections: 0,
            }
        }

        fn attrs_of(entry: &Entry) -> FileAttributes {
            match entry {
                Entry::Dir { mode } => FileAttributes {
                    permissions: Some(0o040_000 | (mode & 0o7777)),
                    ..FileAttributes::empty()
                },
                Entry::File { bytes, mode } => FileAttributes {
                    size: Some(bytes.len() as u64),
                    permissions: Some(0o100_000 | (mode & 0o7777)),
                    ..FileAttributes::empty()
                },
            }
        }

        fn parent_dir(path: &str) -> Option<&str> {
            let trimmed = path.trim_end_matches('/');
            let idx = trimmed.rfind('/')?;
            if idx == 0 {
                Some("/")
            } else {
                Some(&trimmed[..idx])
            }
        }

        fn ensure_parent_writable(&self, path: &str) -> Result<(), StatusReply> {
            let Some(parent) = Self::parent_dir(path) else {
                return Ok(());
            };
            match self.entries.get(parent) {
                Some(Entry::Dir { mode }) => {
                    if (*mode & 0o200) == 0 {
                        Err(StatusCode::PermissionDenied.with_message("Permission denied"))
                    } else {
                        Ok(())
                    }
                }
                Some(Entry::File { .. }) => {
                    Err(StatusCode::Failure.with_message("parent is not a directory"))
                }
                None => Err(StatusCode::NoSuchFile.into()),
            }
        }

        fn has_temp_files(&self) -> bool {
            self.entries
                .keys()
                .any(|path| path.contains(".authorized_keys.shellune."))
        }

        fn file_bytes(&self, path: &str) -> Option<&[u8]> {
            match self.entries.get(path) {
                Some(Entry::File { bytes, .. }) => Some(bytes.as_slice()),
                _ => None,
            }
        }

        fn mode_of(&self, path: &str) -> Option<u32> {
            match self.entries.get(path) {
                Some(Entry::Dir { mode } | Entry::File { mode, .. }) => Some(*mode & 0o7777),
                None => None,
            }
        }

        fn authorizes_public_key(&self, presented: &russh::keys::PublicKey) -> bool {
            let Some(Entry::Dir { mode: dir_mode }) = self.entries.get("/home/ops/.ssh") else {
                return false;
            };
            let Some(Entry::File {
                bytes,
                mode: file_mode,
            }) = self.entries.get("/home/ops/.ssh/authorized_keys")
            else {
                return false;
            };
            // Mirror OpenSSH StrictModes: refuse group/other writable .ssh or authorized_keys.
            if (*dir_mode & 0o022) != 0 || (*file_mode & 0o022) != 0 {
                return false;
            }
            let Ok(wire) = presented.to_bytes() else {
                return false;
            };
            let algorithm = presented.algorithm();
            let alg = algorithm.as_str();
            let blob =
                base64::engine::Engine::encode(&base64::engine::general_purpose::STANDARD, &wire);
            contains_key_identity(bytes, alg, &blob)
        }
    }

    struct OpenHandle {
        path: String,
    }

    struct MockSftp {
        fs: Arc<Mutex<VirtualFs>>,
        next_handle: u64,
        handles: HashMap<String, OpenHandle>,
    }

    impl MockSftp {
        fn new(fs: Arc<Mutex<VirtualFs>>) -> Self {
            Self {
                fs,
                next_handle: 1,
                handles: HashMap::new(),
            }
        }
    }

    impl SftpHandler for MockSftp {
        type Error = StatusReply;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported.into()
        }

        async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
            let resolved = {
                let fs = self.fs.lock().unwrap();
                if path == "." || path.is_empty() {
                    fs.home.clone()
                } else {
                    path
                }
            };
            Ok(Name {
                id,
                files: vec![File::dummy(resolved)],
            })
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            self.stat(id, path).await
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            let fs = self.fs.lock().unwrap();
            let Some(entry) = fs.entries.get(&path) else {
                return Err(StatusCode::NoSuchFile.into());
            };
            Ok(Attrs {
                id,
                attrs: VirtualFs::attrs_of(entry),
            })
        }

        async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
            let Some(open) = self.handles.get(&handle) else {
                return Err(StatusCode::Failure.into());
            };
            self.stat(id, open.path.clone()).await
        }

        async fn mkdir(
            &mut self,
            id: u32,
            path: String,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            match fs.fault {
                FaultMode::PermissionDeniedOnWrite => {
                    return Err(StatusCode::PermissionDenied.with_message("Permission denied"));
                }
                FaultMode::ReadOnlyViaPermissionDenied => {
                    return Err(StatusCode::PermissionDenied.with_message("Read-only file system"));
                }
                FaultMode::ReadOnlyViaFailure => {
                    return Err(StatusCode::Failure.with_message("Read-only file system"));
                }
                _ => {}
            }
            if fs.entries.contains_key(&path) {
                return Err(StatusCode::Failure.with_message("already exists"));
            }
            fs.ensure_parent_writable(&path)?;
            let mode = attrs.permissions.unwrap_or(0o755) & 0o7777;
            fs.entries.insert(path, Entry::Dir { mode });
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }

        async fn setstat(
            &mut self,
            id: u32,
            path: String,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            match fs.fault {
                FaultMode::PermissionDeniedOnWrite => {
                    return Err(StatusCode::PermissionDenied.with_message("Permission denied"));
                }
                FaultMode::ReadOnlyViaPermissionDenied => {
                    return Err(StatusCode::PermissionDenied.with_message("Read-only file system"));
                }
                FaultMode::ReadOnlyViaFailure => {
                    return Err(StatusCode::Failure.with_message("Read-only file system"));
                }
                _ => {}
            }
            let Some(entry) = fs.entries.get_mut(&path) else {
                return Err(StatusCode::NoSuchFile.into());
            };
            if let Some(perms) = attrs.permissions {
                match entry {
                    Entry::Dir { mode } | Entry::File { mode, .. } => {
                        *mode = perms & 0o7777;
                    }
                }
            }
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }

        async fn open(
            &mut self,
            id: u32,
            filename: String,
            pflags: OpenFlags,
            attrs: FileAttributes,
        ) -> Result<Handle, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            let wants_write = pflags.contains(OpenFlags::WRITE)
                || pflags.contains(OpenFlags::CREATE)
                || pflags.contains(OpenFlags::TRUNCATE);
            if wants_write {
                match fs.fault {
                    FaultMode::PermissionDeniedOnWrite => {
                        return Err(StatusCode::PermissionDenied.with_message("Permission denied"));
                    }
                    FaultMode::ReadOnlyViaPermissionDenied => {
                        return Err(
                            StatusCode::PermissionDenied.with_message("Read-only file system")
                        );
                    }
                    FaultMode::ReadOnlyViaFailure => {
                        return Err(StatusCode::Failure.with_message("Read-only file system"));
                    }
                    FaultMode::PermissionDeniedOnFallbackOpen
                        if filename.ends_with("/authorized_keys") =>
                    {
                        return Err(StatusCode::PermissionDenied.with_message("Permission denied"));
                    }
                    _ => {}
                }
            }
            let exists = fs.entries.contains_key(&filename);
            if pflags.contains(OpenFlags::CREATE) && pflags.contains(OpenFlags::EXCLUDE) && exists {
                return Err(StatusCode::Failure.with_message("file already exists"));
            }
            if !exists {
                if !pflags.contains(OpenFlags::CREATE) {
                    return Err(StatusCode::NoSuchFile.into());
                }
                fs.ensure_parent_writable(&filename)?;
                let mode = attrs.permissions.unwrap_or(0o644) & 0o7777;
                fs.entries.insert(
                    filename.clone(),
                    Entry::File {
                        bytes: Vec::new(),
                        mode,
                    },
                );
            } else {
                if wants_write
                    && matches!(
                        fs.entries.get(&filename),
                        Some(Entry::File { mode, .. }) if (*mode & 0o200) == 0
                    )
                {
                    return Err(StatusCode::PermissionDenied.with_message("Permission denied"));
                }
                if pflags.contains(OpenFlags::TRUNCATE) {
                    match fs.entries.get_mut(&filename) {
                        Some(Entry::File { bytes, .. }) => bytes.clear(),
                        _ => return Err(StatusCode::Failure.with_message("not a regular file")),
                    }
                }
            }
            let handle = format!("h{}", self.next_handle);
            self.next_handle += 1;
            self.handles
                .insert(handle.clone(), OpenHandle { path: filename });
            Ok(Handle { id, handle })
        }

        async fn read(
            &mut self,
            id: u32,
            handle: String,
            offset: u64,
            len: u32,
        ) -> Result<Data, Self::Error> {
            let Some(open) = self.handles.get(&handle) else {
                return Err(StatusCode::Failure.into());
            };
            let fs = self.fs.lock().unwrap();
            let Some(Entry::File { bytes, .. }) = fs.entries.get(&open.path) else {
                return Err(StatusCode::NoSuchFile.into());
            };
            let start = offset as usize;
            if start >= bytes.len() {
                return Err(StatusCode::Eof.into());
            }
            let end = start.saturating_add(len as usize).min(bytes.len());
            Ok(Data {
                id,
                data: bytes[start..end].to_vec(),
            })
        }

        async fn write(
            &mut self,
            id: u32,
            handle: String,
            offset: u64,
            data: Vec<u8>,
        ) -> Result<Status, Self::Error> {
            let Some(open) = self.handles.get(&handle) else {
                return Err(StatusCode::Failure.into());
            };
            let mut fs = self.fs.lock().unwrap();
            if matches!(fs.fault, FaultMode::FailMidWriteOnTemp)
                && open.path.contains(".authorized_keys.shellune.")
            {
                return Err(
                    StatusCode::Failure.with_message("simulated disk full during temp write")
                );
            }
            let Some(Entry::File { bytes, .. }) = fs.entries.get_mut(&open.path) else {
                return Err(StatusCode::NoSuchFile.into());
            };
            let start = offset as usize;
            let end = start.saturating_add(data.len());
            if bytes.len() < end {
                bytes.resize(end, 0);
            }
            bytes[start..end].copy_from_slice(&data);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }

        async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
            self.handles.remove(&handle);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }

        async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            fs.ensure_parent_writable(&filename)?;
            if fs.entries.remove(&filename).is_none() {
                return Err(StatusCode::NoSuchFile.into());
            }
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }

        async fn rename(
            &mut self,
            id: u32,
            oldpath: String,
            newpath: String,
        ) -> Result<Status, Self::Error> {
            let mut fs = self.fs.lock().unwrap();
            fs.ensure_parent_writable(&oldpath)?;
            fs.ensure_parent_writable(&newpath)?;
            if fs.entries.contains_key(&newpath) && !fs.allow_overwrite_rename {
                fs.overwrite_rename_rejections += 1;
                return Err(StatusCode::Failure.with_message("target exists (SFTP v3)"));
            }
            let Some(entry) = fs.entries.remove(&oldpath) else {
                return Err(StatusCode::NoSuchFile.into());
            };
            fs.entries.insert(newpath, entry);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "Ok".to_owned(),
                language_tag: "en-US".to_owned(),
            })
        }
    }

    struct MockSshPeer {
        fs: Arc<Mutex<VirtualFs>>,
        channels: HashMap<ChannelId, tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    }

    impl server::Handler for MockSshPeer {
        type Error = russh::Error;

        async fn auth_password(
            &mut self,
            _: &str,
            password: &str,
        ) -> Result<server::Auth, Self::Error> {
            if password == "deploy-pass" {
                Ok(server::Auth::Accept)
            } else {
                Ok(server::Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn auth_publickey(
            &mut self,
            _: &str,
            public_key: &russh::keys::PublicKey,
        ) -> Result<server::Auth, Self::Error> {
            let accepted = self.fs.lock().unwrap().authorizes_public_key(public_key);
            if accepted {
                Ok(server::Auth::Accept)
            } else {
                Ok(server::Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut ServerSession,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            name: &str,
            session: &mut ServerSession,
        ) -> Result<(), Self::Error> {
            let sftp_enabled = self.fs.lock().unwrap().sftp_enabled;
            if name != "sftp" || !sftp_enabled {
                return session.channel_failure(channel);
            }
            let (client_side, server_side) = tokio::io::duplex(64 * 1024);
            let (mut from_sftp, mut to_sftp) = tokio::io::split(client_side);
            let (in_tx, mut in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
            self.channels.insert(channel, in_tx);
            let handle = session.handle();
            tokio::spawn(async move {
                while let Some(chunk) = in_rx.recv().await {
                    if to_sftp.write_all(&chunk).await.is_err() {
                        break;
                    }
                    let _ = to_sftp.flush().await;
                }
                let _ = to_sftp.shutdown().await;
            });
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                loop {
                    match from_sftp.read(&mut buf).await {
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
            });
            russh_sftp::server::run(server_side, MockSftp::new(Arc::clone(&self.fs))).await;
            session.channel_success(channel)
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            _: &mut ServerSession,
        ) -> Result<(), Self::Error> {
            if let Some(tx) = self.channels.get(&channel) {
                let _ = tx.send(data.to_vec());
            }
            Ok(())
        }

        async fn channel_eof(
            &mut self,
            channel: ChannelId,
            _: &mut ServerSession,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            Ok(())
        }

        async fn channel_close(
            &mut self,
            channel: ChannelId,
            _: &mut ServerSession,
        ) -> Result<(), Self::Error> {
            self.channels.remove(&channel);
            Ok(())
        }
    }

    fn connect_password_transport(
        port: u16,
        known: KnownHostKey,
    ) -> (RemoteSession, SharedSshTransport) {
        let mut session = RemoteSession::connect(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "ops",
                AuthMethod::password("deploy-pass"),
                PtySize::default(),
                known,
            )
            .without_shell(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            for event in session.drain() {
                match event {
                    RemoteEvent::Connected => {
                        let transport = session
                            .shared_transport()
                            .expect("connected session has shared transport");
                        return (session, transport);
                    }
                    RemoteEvent::Failed(err) => panic!("mock ssh connect failed: {err}"),
                    _ => {}
                }
            }
            assert!(Instant::now() < deadline, "mock ssh connect timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn deploy_public_key_covers_first_deploy_idempotency_permissions_fallbacks_and_errors() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let host_key =
            ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[42; 32]));
        let known = KnownHostKey::Trusted {
            fingerprint: host_key
                .public_key()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string(),
        };
        let fs = Arc::new(Mutex::new(VirtualFs::new()));
        let config = Arc::new(server::Config {
            keys: vec![host_key],
            ..Default::default()
        });
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_fs = Arc::clone(&fs);
        let server_task = runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = Arc::clone(&config);
                let peer = MockSshPeer {
                    fs: Arc::clone(&accept_fs),
                    channels: HashMap::new(),
                };
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, socket, peer).await {
                        let _ = running.await;
                    }
                });
            }
        });

        let key1 = generate_with_comment(ManagedKeyKind::Ed25519, "ops@workstation").unwrap();
        let pub1 = public_data(&key1).unwrap();
        let pem1 = export_private_key(&key1, None).unwrap();

        let key2 = generate_with_comment(ManagedKeyKind::Ed25519, "ops@laptop").unwrap();
        let pub2 = public_data(&key2).unwrap();
        let pem2 = export_private_key(&key2, None).unwrap();

        let key3 = generate_with_comment(ManagedKeyKind::Ed25519, "ops@backup").unwrap();
        let pub3 = public_data(&key3).unwrap();
        let pem3 = export_private_key(&key3, None).unwrap();

        let (mut session, transport) = connect_password_transport(port, known.clone());
        let cancel = AtomicBool::new(false);

        // 1. First deploy into empty home creates ~/.ssh (0o700) and authorized_keys (0o600),
        //    and the deployed key immediately passes non-destructive key authentication.
        let outcome = runtime
            .block_on(deploy_public_key(&transport, &pub1.authorized_key, &cancel))
            .expect("first deploy succeeds");
        assert_eq!(
            outcome,
            DeployKeyOutcome::Deployed {
                authorized_keys_path: "/home/ops/.ssh/authorized_keys".to_owned(),
                fingerprint: pub1.fingerprint.clone(),
                algorithm: "ssh-ed25519".to_owned(),
            }
        );
        {
            let state = fs.lock().unwrap();
            assert_eq!(state.mode_of("/home/ops/.ssh"), Some(SSH_DIR_MODE));
            assert_eq!(
                state.mode_of("/home/ops/.ssh/authorized_keys"),
                Some(AUTHORIZED_KEYS_MODE)
            );
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(format!("{}\n", pub1.authorized_key).as_bytes())
            );
            assert!(
                !state.has_temp_files(),
                "no leftover temp file after deploy"
            );
        }
        let verify_ok = runtime.block_on(verify_deployed_key_direct(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "ops",
                AuthMethod::managed_key(pem1.clone()),
                PtySize::default(),
                known.clone(),
            ),
            &cancel,
        ));
        assert!(
            verify_ok.is_ok(),
            "deployed key authenticates cleanly: {verify_ok:?}"
        );

        // Undeployed key fails verification with AuthFailed.
        let verify_unauth = runtime.block_on(verify_deployed_key_direct(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "ops",
                AuthMethod::managed_key(pem2.clone()),
                PtySize::default(),
                known.clone(),
            ),
            &cancel,
        ));
        assert!(
            matches!(verify_unauth, Err(DeployKeyError::AuthFailed { .. })),
            "undeployed key must produce AuthFailed, got {verify_unauth:?}"
        );

        // 2. Idempotent rerun with different comment returns AlreadyPresent without duplicates.
        let parsed1 = keys::parse_authorized_key(&pub1.authorized_key).unwrap();
        let same_key_other_comment = format!("ssh-ed25519 {} renamed-comment", parsed1.key_blob);
        let rerun = runtime
            .block_on(deploy_public_key(
                &transport,
                &same_key_other_comment,
                &cancel,
            ))
            .expect("idempotent rerun succeeds");
        assert!(rerun.is_already_present());
        {
            let state = fs.lock().unwrap();
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(format!("{}\n", pub1.authorized_key).as_bytes())
            );
        }

        // 3. Permissive modes (0o755 / 0o644), missing trailing newline, and atomic overwrite rename.
        {
            let mut state = fs.lock().unwrap();
            state
                .entries
                .insert("/home/ops/.ssh".to_owned(), Entry::Dir { mode: 0o755 });
            state.entries.insert(
                "/home/ops/.ssh/authorized_keys".to_owned(),
                Entry::File {
                    bytes: format!(
                        "# keep this comment\nfrom=\"10.0.0.1\" {}",
                        pub1.authorized_key
                    )
                    .into_bytes(),
                    mode: 0o644,
                },
            );
        }
        // Option-prefixed existing entry still deduplicates key1 and tightens permissions!
        let dedup_opt = runtime
            .block_on(deploy_public_key(&transport, &pub1.authorized_key, &cancel))
            .expect("option-prefixed key deduplicates");
        assert!(dedup_opt.is_already_present());
        {
            let state = fs.lock().unwrap();
            assert_eq!(state.mode_of("/home/ops/.ssh"), Some(SSH_DIR_MODE));
            assert_eq!(
                state.mode_of("/home/ops/.ssh/authorized_keys"),
                Some(AUTHORIZED_KEYS_MODE)
            );
        }
        // Appending key2 inserts missing newline and preserves original bytes verbatim.
        let append2 = runtime
            .block_on(deploy_public_key(&transport, &pub2.authorized_key, &cancel))
            .expect("append key2 via atomic rename");
        assert!(append2.is_deployed());
        {
            let state = fs.lock().unwrap();
            let expected = format!(
                "# keep this comment\nfrom=\"10.0.0.1\" {}\n{}\n",
                pub1.authorized_key, pub2.authorized_key
            );
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(expected.as_bytes())
            );
            assert!(!state.has_temp_files());
        }

        // 4. SFTP v3 non-overwriting rename fallback + CRLF preservation + real key login.
        {
            let mut state = fs.lock().unwrap();
            state.allow_overwrite_rename = false;
            state.overwrite_rename_rejections = 0;
            state.entries.insert(
                "/home/ops/.ssh/authorized_keys".to_owned(),
                Entry::File {
                    bytes: format!("{}\r\n", pub1.authorized_key).into_bytes(),
                    mode: 0o644,
                },
            );
        }
        let append3 = runtime
            .block_on(deploy_public_key(&transport, &pub3.authorized_key, &cancel))
            .expect("append key3 via SFTP v3 fallback");
        assert!(append3.is_deployed());
        {
            let state = fs.lock().unwrap();
            assert_eq!(
                state.overwrite_rename_rejections, 1,
                "fallback path must exercise SFTP v3 rename rejection"
            );
            assert_eq!(
                state.mode_of("/home/ops/.ssh/authorized_keys"),
                Some(AUTHORIZED_KEYS_MODE)
            );
            let expected = format!("{}\r\n{}\r\n", pub1.authorized_key, pub3.authorized_key);
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(expected.as_bytes())
            );
            assert!(!state.has_temp_files());
        }
        let verify_key3 = runtime.block_on(verify_deployed_key_direct(
            ConnectRequest::new(
                "127.0.0.1",
                port,
                "ops",
                AuthMethod::managed_key(pem3),
                PtySize::default(),
                known.clone(),
            ),
            &cancel,
        ));
        assert!(
            verify_key3.is_ok(),
            "key deployed via fallback authenticates cleanly"
        );

        // 5. Failure protection: PermissionDenied, ReadOnlyFilesystem (both status codes),
        //    mid-write temp failure, and fallback open PermissionDenied all preserve the
        //    original authorized_keys byte-for-byte and leave no temp files behind.
        let snapshot_before = fs
            .lock()
            .unwrap()
            .file_bytes("/home/ops/.ssh/authorized_keys")
            .unwrap()
            .to_vec();
        for (name, fault, allow_rename, check) in [
            (
                "permission denied",
                FaultMode::PermissionDeniedOnWrite,
                true,
                (|e: &DeployKeyError| matches!(e, DeployKeyError::PermissionDenied { .. }))
                    as fn(&DeployKeyError) -> bool,
            ),
            (
                "read-only via PermissionDenied",
                FaultMode::ReadOnlyViaPermissionDenied,
                true,
                |e| matches!(e, DeployKeyError::ReadOnlyFilesystem { .. }),
            ),
            (
                "read-only via Failure",
                FaultMode::ReadOnlyViaFailure,
                true,
                |e| matches!(e, DeployKeyError::ReadOnlyFilesystem { .. }),
            ),
            (
                "mid-write failure on temp file",
                FaultMode::FailMidWriteOnTemp,
                true,
                |e| matches!(e, DeployKeyError::Io { .. }),
            ),
            (
                "permission denied on fallback open",
                FaultMode::PermissionDeniedOnFallbackOpen,
                false,
                |e| matches!(e, DeployKeyError::PermissionDenied { .. }),
            ),
        ] {
            {
                let mut state = fs.lock().unwrap();
                state.fault = fault;
                state.allow_overwrite_rename = allow_rename;
            }
            let err = runtime
                .block_on(deploy_public_key(&transport, &pub2.authorized_key, &cancel))
                .expect_err(&format!("expected failure for {name}"));
            assert!(check(&err), "unexpected error variant for {name}: {err:?}");
            let state = fs.lock().unwrap();
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(snapshot_before.as_slice()),
                "original authorized_keys must remain intact after {name}"
            );
            assert!(
                !state.has_temp_files(),
                "temp file must be cleaned up after {name}"
            );
        }
        fs.lock().unwrap().fault = FaultMode::None;

        // 5b. Owner-read-only ~/.ssh (0o500) must NOT have 0o200 silently granted via setstat;
        //     deploying a new key must fail with PermissionDenied while keeping ~/.ssh at 0o500
        //     and authorized_keys untouched. Likewise, an AlreadyPresent key in a 0o400
        //     authorized_keys (even on a read-only filesystem) must succeed without loosening 0o400.
        {
            let mut state = fs.lock().unwrap();
            state.allow_overwrite_rename = true;
            state
                .entries
                .insert("/home/ops/.ssh".to_owned(), Entry::Dir { mode: 0o500 });
            state.entries.insert(
                "/home/ops/.ssh/authorized_keys".to_owned(),
                Entry::File {
                    bytes: snapshot_before.clone(),
                    mode: 0o400,
                },
            );
        }
        let ro_dir_err = runtime
            .block_on(deploy_public_key(&transport, &pub2.authorized_key, &cancel))
            .expect_err("0o500 ~/.ssh must deny creating temp file");
        assert!(
            matches!(ro_dir_err, DeployKeyError::PermissionDenied { .. }),
            "expected PermissionDenied for 0o500 ~/.ssh, got {ro_dir_err:?}"
        );
        {
            let state = fs.lock().unwrap();
            assert_eq!(
                state.mode_of("/home/ops/.ssh"),
                Some(0o500),
                "~/.ssh must remain 0o500 and never have owner write silently added"
            );
            assert_eq!(
                state.mode_of("/home/ops/.ssh/authorized_keys"),
                Some(0o400),
                "authorized_keys must remain 0o400"
            );
            assert_eq!(
                state.file_bytes("/home/ops/.ssh/authorized_keys"),
                Some(snapshot_before.as_slice()),
                "authorized_keys bytes must remain intact"
            );
            assert!(!state.has_temp_files());
        }
        // AlreadyPresent on 0o400 authorized_keys under 0o500 ~/.ssh + read-only FS fault
        // succeeds without calling setstat or weakening 0o400 to 0o600.
        fs.lock().unwrap().fault = FaultMode::ReadOnlyViaPermissionDenied;
        let ro_already = runtime
            .block_on(deploy_public_key(&transport, &pub1.authorized_key, &cancel))
            .expect("AlreadyPresent on 0o400 authorized_keys must not write or chmod");
        assert!(ro_already.is_already_present());
        {
            let state = fs.lock().unwrap();
            assert_eq!(state.mode_of("/home/ops/.ssh"), Some(0o500));
            assert_eq!(state.mode_of("/home/ops/.ssh/authorized_keys"), Some(0o400));
        }
        // Restore writable ~/.ssh and clear fault for subsequent checks.
        {
            let mut state = fs.lock().unwrap();
            state.fault = FaultMode::None;
            state
                .entries
                .insert("/home/ops/.ssh".to_owned(), Entry::Dir { mode: 0o700 });
            state.entries.insert(
                "/home/ops/.ssh/authorized_keys".to_owned(),
                Entry::File {
                    bytes: snapshot_before.clone(),
                    mode: 0o600,
                },
            );
        }

        // 6. InvalidKey and Cancelled fail before touching the server.
        assert!(matches!(
            runtime.block_on(deploy_public_key(&transport, "not a valid key", &cancel)),
            Err(DeployKeyError::InvalidKey { .. })
        ));
        let pre_cancelled = AtomicBool::new(true);
        assert_eq!(
            runtime.block_on(deploy_public_key(
                &transport,
                &pub2.authorized_key,
                &pre_cancelled
            )),
            Err(DeployKeyError::Cancelled)
        );

        // 7. SftpUnavailable when the server refuses the SFTP subsystem.
        fs.lock().unwrap().sftp_enabled = false;
        let sftp_err = runtime
            .block_on(deploy_public_key(&transport, &pub2.authorized_key, &cancel))
            .expect_err("disabled sftp subsystem must fail");
        assert!(
            matches!(sftp_err, DeployKeyError::SftpUnavailable { .. }),
            "expected SftpUnavailable, got {sftp_err:?}"
        );

        // 8. ConnectError / ChainFailure mapping preserves AuthFailed & Cancelled.
        assert!(matches!(
            DeployKeyError::from_connect_error(&ConnectError::AuthRejected),
            DeployKeyError::AuthFailed { .. }
        ));
        assert_eq!(
            DeployKeyError::from_chain_failure(&ChainFailure::Cancelled { hop: None }),
            DeployKeyError::Cancelled
        );

        session.close();
        server_task.abort();
    }
}
