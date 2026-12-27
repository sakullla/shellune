//! Turning the credentials of one attempt into something the transport can use (R4).
//!
//! This is the only place that opens a key file, and the passphrase is borrowed for
//! the single decrypt call. Nothing here writes a secret anywhere: the errors name the
//! path and the problem, never the value.

use std::path::Path;

use russh::keys::PrivateKey;
use shellune_core::SecretString;
use zeroize::Zeroizing;

use crate::error::ConnectError;

/// Reads a private key file, decrypting it when a passphrase was given.
///
/// # Errors
///
/// Returns [ConnectError::KeyUnreadable] for a blank path or a file this account
/// cannot read, [ConnectError::KeyEncrypted] when the file needs a passphrase that
/// was not given, [ConnectError::KeyDecryptFailed] when the passphrase is wrong and
/// [ConnectError::KeyInvalid] for content that is not an OpenSSH private key.
pub fn load_private_key(
    path: &str,
    passphrase: Option<&SecretString>,
) -> Result<PrivateKey, ConnectError> {
    let chosen = path.trim();
    if chosen.is_empty() {
        return Err(ConnectError::KeyUnreadable {
            path: String::new(),
            reason: "no key file was chosen".to_owned(),
        });
    }
    // `~` is the home folder in every SSH configuration, and a host imported from one
    // keeps the path as it was written; the file system does not expand it, so a path
    // like `~/.ssh/id_ed25519` would otherwise be looked up literally and not found.
    let expanded = expand_home(chosen);
    let key_path = expanded.as_path();

    // The file holds the private key itself, so the text is zeroed when it is
    // dropped instead of being left in an ordinary String.
    let pem = Zeroizing::new(std::fs::read_to_string(key_path).map_err(|error| {
        ConnectError::KeyUnreadable {
            path: chosen.to_owned(),
            reason: error.to_string(),
        }
    })?);
    // The parsing and decrypting are shared with the managed keys of the vault
    // (crate::keys); this function adds only the reading of a file, which is
    // what makes it the one place a key file is opened.
    crate::keys::parse_private_key(pem.as_str(), passphrase)
        .map_err(|error| key_error(chosen, error))
}

/// Names a parsed key file's refusal the way a session reports it.
fn key_error(path: &str, error: crate::keys::ManagedKeyError) -> ConnectError {
    match error {
        crate::keys::ManagedKeyError::EncryptedWithoutPassphrase => ConnectError::KeyEncrypted {
            path: path.to_owned(),
        },
        crate::keys::ManagedKeyError::PassphraseRejected => ConnectError::KeyDecryptFailed {
            path: path.to_owned(),
        },
        other => ConnectError::KeyInvalid {
            path: path.to_owned(),
            reason: other.to_string(),
        },
    }
}

/// Replaces a leading `~` (alone, or before `/` or `\\`) with the user's home folder.
///
/// Anything else is returned unchanged, including `~user/...`, which names another
/// account's home and is not this program's to resolve, and a path when no home folder
/// is known.
#[must_use]
pub fn expand_home(path: &str) -> std::path::PathBuf {
    expand_home_with(path, home_dir().as_deref())
}

fn home_dir() -> Option<std::path::PathBuf> {
    let windows_home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        None
    };
    windows_home
        .or_else(|| std::env::var_os("HOME"))
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
}

fn expand_home_with(path: &str, home: Option<&Path>) -> std::path::PathBuf {
    let Some(home) = home else {
        return std::path::PathBuf::from(path);
    };
    if path == "~" {
        return home.to_path_buf();
    }
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None => std::path::PathBuf::from(path),
    }
}
