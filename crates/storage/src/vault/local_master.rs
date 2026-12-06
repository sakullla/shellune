//! Device-local master passphrase protection for the vault's local unseal key (R4, R12).
//!
//! Instead of modifying `vault.json`'s synced [`VaultCipher`](super::VaultCipher) envelope,
//! this module stores a device-local file (`vault-local-master.json`, mode `0600` on Unix)
//! that seals the 32-byte local unseal key with AES-256-GCM under a key derived from the
//! user's master passphrase via Argon2id (64 MiB, 3 iterations, 1 lane by default).
//!
//! Because `vault-local-master.json` stays strictly on this device and is never included in
//! portable backups or WebDAV sync documents, enabling a local master passphrase keeps
//! `vault.json` 100% compatible with existing WebDAV v2 peers while closing the gap on
//! Linux and non-biometric devices where OS keyring auto-unsealing would otherwise never lock.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use shellune_core::SecretString;
use zeroize::Zeroizing;

use crate::credentials::{AppSecret, SecretStore};
use crate::portable::KdfParams;
use crate::store::{StorageLock, write_atomic_file};

use super::crypto;
use super::store::VaultStoreError;

/// Name of the device-local master passphrase file inside the data directory.
pub const LOCAL_MASTER_FILE_NAME: &str = "vault-local-master.json";

/// Format discriminator written into `vault-local-master.json`.
pub const LOCAL_MASTER_FORMAT: &str = "shellune-local-master";

/// Format version written into `vault-local-master.json`.
pub const LOCAL_MASTER_FORMAT_VERSION: u32 = 1;

const KDF_ARGON2ID: &str = "argon2id";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const SALT_LEN: usize = 16;
const MIN_SALT_LEN: usize = 8;
const MAX_SALT_LEN: usize = 64;
const MIN_CIPHERTEXT_LEN: usize = 16;
const LOCAL_MASTER_AAD: &[u8] = b"shellune-local-master/1/unseal-key";

/// Default Argon2id parameters for local master passphrase wrapping (64 MiB, 3 passes, 1 lane).
#[must_use]
pub fn default_local_master_kdf() -> KdfParams {
    KdfParams::new(64 * 1024, 3, 1).expect("64 MiB / 3 iter / 1 lane is within KdfParams bounds")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalMasterKdf {
    algorithm: String,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
}

impl LocalMasterKdf {
    fn params(&self) -> Result<KdfParams, VaultStoreError> {
        if self.algorithm != KDF_ARGON2ID {
            return Err(VaultStoreError::Corrupt {
                reason: format!(
                    "local master file uses key derivation \"{}\", which this build does not read",
                    self.algorithm
                ),
            });
        }
        KdfParams::new(self.memory_kib, self.iterations, self.parallelism).ok_or_else(|| {
            VaultStoreError::Corrupt {
                reason:
                    "local master file asks key derivation for a cost this build will not spend"
                        .to_owned(),
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalMasterFile {
    format: String,
    version: u32,
    kdf: LocalMasterKdf,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Manages `vault-local-master.json` in one data directory.
#[derive(Clone, Debug)]
pub struct LocalMasterStore {
    root: PathBuf,
}

impl LocalMasterStore {
    /// A local master store inside `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// A local master store in the platform's per-user data directory.
    #[must_use]
    pub fn default_location() -> Self {
        Self::at(crate::store::data_directory())
    }

    /// Directory holding `vault-local-master.json`.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to `vault-local-master.json`.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(LOCAL_MASTER_FILE_NAME)
    }

    /// Whether a local master passphrase file is present on this device.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.path().exists()
    }

    /// Seals `local_secret` (the base64-encoded 32-byte local unseal key) under `passphrase`
    /// and writes `vault-local-master.json` atomically with private permissions.
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::EmptySecret`] when `passphrase` is blank,
    /// [`VaultStoreError::Invalid`] when `local_secret` is not a valid 32-byte base64 key,
    /// or encryption/write errors. Any previous file stays intact on error.
    pub fn seal_local_secret(
        &self,
        local_secret: &SecretString,
        passphrase: &SecretString,
        kdf: KdfParams,
    ) -> Result<(), VaultStoreError> {
        check_passphrase_non_empty(passphrase)?;
        let kdf = crypto::checked_kdf(kdf)?;
        let raw_key = crypto::decode_local_key(local_secret)?;
        let salt = crypto::random(SALT_LEN)?;
        let nonce = crypto::random(NONCE_LEN)?;
        let kek = crypto::derive_kek(passphrase, salt.as_slice(), kdf)
            .map_err(|reason| VaultStoreError::Encrypt { reason })?;
        let ciphertext = crypto::seal_bytes(
            kek.as_slice(),
            nonce.as_slice(),
            raw_key.as_slice(),
            LOCAL_MASTER_AAD,
        )
        .map_err(|reason| VaultStoreError::Encrypt { reason })?;

        let file = LocalMasterFile {
            format: LOCAL_MASTER_FORMAT.to_owned(),
            version: LOCAL_MASTER_FORMAT_VERSION,
            kdf: LocalMasterKdf {
                algorithm: KDF_ARGON2ID.to_owned(),
                memory_kib: kdf.memory_kib(),
                iterations: kdf.iterations(),
                parallelism: kdf.parallelism(),
            },
            salt: STANDARD.encode(salt.as_slice()),
            nonce: STANDARD.encode(nonce.as_slice()),
            ciphertext: STANDARD.encode(ciphertext.as_slice()),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|error| VaultStoreError::Encode {
            reason: error.to_string(),
        })?;
        write_atomic_file(&self.root, LOCAL_MASTER_FILE_NAME, &bytes).map_err(|error| {
            VaultStoreError::Write {
                path: self.path(),
                reason: error.to_string(),
            }
        })
    }

    /// Unseals the 32-byte local unseal secret from `vault-local-master.json` using `passphrase`.
    ///
    /// Never modifies any file on disk; wrong passphrases fail with [`VaultStoreError::Sealed`].
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::Missing`], [`VaultStoreError::EmptySecret`],
    /// [`VaultStoreError::UnsupportedVersion`], [`VaultStoreError::Corrupt`],
    /// or [`VaultStoreError::Sealed`].
    pub fn unseal_local_secret(
        &self,
        passphrase: &SecretString,
    ) -> Result<SecretString, VaultStoreError> {
        check_passphrase_non_empty(passphrase)?;
        let file = self.read_file()?;
        let params = file.kdf.params()?;
        let salt = decode_len_range("salt", &file.salt, MIN_SALT_LEN, MAX_SALT_LEN)?;
        let nonce = decode_exact("nonce", &file.nonce, NONCE_LEN)?;
        let ciphertext = decode_min("ciphertext", &file.ciphertext, MIN_CIPHERTEXT_LEN)?;
        let kek = crypto::derive_kek(passphrase, salt.as_slice(), params)
            .map_err(|reason| VaultStoreError::Encrypt { reason })?;
        let raw_key = crypto::open_bytes(
            kek.as_slice(),
            nonce.as_slice(),
            ciphertext.as_slice(),
            LOCAL_MASTER_AAD,
        )
        .map_err(|_| VaultStoreError::Sealed)?;
        if raw_key.len() != KEY_LEN {
            return Err(VaultStoreError::Corrupt {
                reason: "the local master file opened to a key of the wrong length".to_owned(),
            });
        }
        Ok(SecretString::new(STANDARD.encode(raw_key.as_slice())))
    }

    /// Enables local master passphrase protection on this device:
    ///
    /// 1. Refuses with [`VaultStoreError::AlreadyExists`] if `vault-local-master.json`
    ///    is already configured (callers must use [`Self::change_passphrase`],
    ///    [`Self::disable`], or explicit [`Self::remove_file`] instead of overwriting).
    /// 2. Loads the existing `AppSecret::VaultLocalUnseal` from `secrets` (or creates a
    ///    fresh random 32-byte local unseal key if none exists yet).
    /// 3. Atomically seals it into `vault-local-master.json`.
    /// 4. Removes the plaintext `AppSecret::VaultLocalUnseal` from OS keyring `secrets`.
    ///    If clearing the keyring entry fails, rolls back `vault-local-master.json` and
    ///    returns [`VaultStoreError::SystemStore`] so no stale plaintext entry is left behind.
    ///
    /// Returns the unsealed local secret so the caller can keep the current session unlocked.
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::AlreadyExists`], [`VaultStoreError::EmptySecret`],
    /// [`VaultStoreError::SystemStore`], or encryption/write errors.
    pub fn enable(
        &self,
        passphrase: &SecretString,
        kdf: KdfParams,
        secrets: &dyn SecretStore,
    ) -> Result<SecretString, VaultStoreError> {
        check_passphrase_non_empty(passphrase)?;
        if self.is_configured() {
            return Err(VaultStoreError::AlreadyExists { path: self.path() });
        }
        let (local_secret, had_keyring_secret) = match secrets.load_app(AppSecret::VaultLocalUnseal)
        {
            Ok(Some(secret)) => (secret, true),
            Ok(None) => (crypto::generate_local_secret()?, false),
            Err(error) => {
                return Err(VaultStoreError::SystemStore {
                    reason: error.to_string(),
                });
            }
        };
        self.seal_local_secret(&local_secret, passphrase, kdf)?;
        if had_keyring_secret && let Err(error) = secrets.forget_app(AppSecret::VaultLocalUnseal) {
            let _ = self.remove_file();
            return Err(VaultStoreError::SystemStore {
                reason: error.to_string(),
            });
        }
        Ok(local_secret)
    }

    /// Changes the local master passphrase after verifying `current_passphrase`.
    ///
    /// The underlying 32-byte local unseal key stays identical, so `vault.json` does not need
    /// to be re-sealed. Returns the unsealed local secret on success.
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::Sealed`] if `current_passphrase` is wrong (leaving the file
    /// untouched), [`VaultStoreError::EmptySecret`] if either passphrase is blank, or write errors.
    pub fn change_passphrase(
        &self,
        current_passphrase: &SecretString,
        new_passphrase: &SecretString,
        kdf: KdfParams,
    ) -> Result<SecretString, VaultStoreError> {
        check_passphrase_non_empty(current_passphrase)?;
        check_passphrase_non_empty(new_passphrase)?;
        let local_secret = self.unseal_local_secret(current_passphrase)?;
        self.seal_local_secret(&local_secret, new_passphrase, kdf)?;
        Ok(local_secret)
    }

    /// Disables local master passphrase protection after verifying `current_passphrase`,
    /// migrating the 32-byte local unseal key back to the OS keyring before removing
    /// `vault-local-master.json`.
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::Sealed`] on wrong passphrase, [`VaultStoreError::SystemStore`]
    /// if the OS keyring cannot store the migrated secret (leaving `vault-local-master.json`
    /// intact), or write errors.
    pub fn disable(
        &self,
        current_passphrase: &SecretString,
        secrets: &dyn SecretStore,
    ) -> Result<(), VaultStoreError> {
        let local_secret = self.unseal_local_secret(current_passphrase)?;
        secrets
            .save_app(AppSecret::VaultLocalUnseal, &local_secret)
            .map_err(|error| VaultStoreError::SystemStore {
                reason: error.to_string(),
            })?;
        self.remove_file()?;
        Ok(())
    }

    /// Removes `vault-local-master.json` under the storage lock (used by explicit
    /// user-confirmed reset when the master passphrase was forgotten).
    ///
    /// Returns whether a file existed and was removed.
    ///
    /// # Errors
    ///
    /// Returns [`VaultStoreError::Write`] if locking or removal fails.
    pub fn remove_file(&self) -> Result<bool, VaultStoreError> {
        let path = self.path();
        let _lock = StorageLock::acquire(&self.root).map_err(|error| VaultStoreError::Write {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(VaultStoreError::Write {
                path,
                reason: error.to_string(),
            }),
        }
    }

    fn read_file(&self) -> Result<LocalMasterFile, VaultStoreError> {
        let path = self.path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(VaultStoreError::Missing { path });
            }
            Err(error) => {
                return Err(VaultStoreError::Read {
                    path,
                    reason: error.to_string(),
                });
            }
        };
        let corrupt = |reason: String| VaultStoreError::Corrupt { reason };
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| corrupt(error.to_string()))?;
        let Some(object) = value.as_object() else {
            return Err(corrupt(
                "the local master file is not a JSON object".to_owned(),
            ));
        };
        if object.get("format").and_then(serde_json::Value::as_str) != Some(LOCAL_MASTER_FORMAT) {
            return Err(corrupt(format!(
                "the \"format\" field of the local master file is not \"{LOCAL_MASTER_FORMAT}\""
            )));
        }
        let version = object
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .and_then(|version| u32::try_from(version).ok())
            .ok_or_else(|| {
                corrupt("the local master file has no readable format version".to_owned())
            })?;
        if version > LOCAL_MASTER_FORMAT_VERSION {
            return Err(VaultStoreError::UnsupportedVersion {
                path,
                found: version,
                supported: LOCAL_MASTER_FORMAT_VERSION,
            });
        }
        if version == 0 {
            return Err(corrupt(
                "local master format version 0 was never written by Shellune".to_owned(),
            ));
        }
        serde_json::from_value(value).map_err(|error| corrupt(error.to_string()))
    }
}

fn check_passphrase_non_empty(passphrase: &SecretString) -> Result<(), VaultStoreError> {
    if passphrase.expose().trim().is_empty() {
        return Err(VaultStoreError::EmptySecret {
            which: "local master passphrase",
        });
    }
    Ok(())
}

fn decode_raw(field: &str, text: &str) -> Result<Zeroizing<Vec<u8>>, VaultStoreError> {
    STANDARD
        .decode(text)
        .map(Zeroizing::new)
        .map_err(|_| VaultStoreError::Corrupt {
            reason: format!("the {field} of the local master file is not base64"),
        })
}

fn decode_exact(
    field: &str,
    text: &str,
    len: usize,
) -> Result<Zeroizing<Vec<u8>>, VaultStoreError> {
    let bytes = decode_raw(field, text)?;
    if bytes.len() != len {
        return Err(VaultStoreError::Corrupt {
            reason: format!("the {field} of the local master file has an unusable length"),
        });
    }
    Ok(bytes)
}

fn decode_len_range(
    field: &str,
    text: &str,
    min: usize,
    max: usize,
) -> Result<Zeroizing<Vec<u8>>, VaultStoreError> {
    let bytes = decode_raw(field, text)?;
    if bytes.len() < min || bytes.len() > max {
        return Err(VaultStoreError::Corrupt {
            reason: format!("the {field} of the local master file has an unusable length"),
        });
    }
    Ok(bytes)
}

fn decode_min(field: &str, text: &str, min: usize) -> Result<Zeroizing<Vec<u8>>, VaultStoreError> {
    let bytes = decode_raw(field, text)?;
    if bytes.len() < min {
        return Err(VaultStoreError::Corrupt {
            reason: format!("the {field} of the local master file is shorter than its tag"),
        });
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::MemorySecrets;
    use crate::vault::{UnsealSource, VaultContent, VaultStore};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shellune-local-master-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn cheap_kdf() -> KdfParams {
        KdfParams::new(64, 1, 1).expect("valid")
    }

    #[test]
    fn enable_unseal_change_and_disable_preserve_vault_compatibility() {
        let root = scratch("lifecycle");
        let secrets = MemorySecrets::new();
        let vault_store = VaultStore::at(&root);
        let master = vault_store.local_master();

        // Create a normal vault sealed under OS keyring local secret.
        let content = VaultContent::new();
        vault_store
            .save(
                &content,
                &[],
                &[UnsealSource::LocalMachine],
                cheap_kdf(),
                &secrets,
            )
            .expect("save initial vault");
        let original_vault_bytes = std::fs::read(vault_store.path()).expect("vault.json");
        assert!(
            secrets
                .load_app(AppSecret::VaultLocalUnseal)
                .unwrap()
                .is_some()
        );
        assert!(!master.is_configured());

        // Enable local master passphrase: seals local unseal key and clears OS keyring copy.
        let pass1 = SecretString::new("correct-horse-battery-staple");
        let unlocked = master
            .enable(&pass1, cheap_kdf(), &secrets)
            .expect("enable master passphrase");
        assert!(master.is_configured());
        assert!(
            secrets
                .load_app(AppSecret::VaultLocalUnseal)
                .unwrap()
                .is_none(),
            "OS keyring copy must be cleared once local master file is written"
        );
        // vault.json itself is untouched!
        assert_eq!(
            std::fs::read(vault_store.path()).expect("vault.json"),
            original_vault_bytes
        );

        // Wrong passphrase fails cleanly and leaves file intact.
        let master_bytes_before = std::fs::read(master.path()).expect("master file");
        assert!(matches!(
            vault_store.open(
                &UnsealSource::LocalMasterPassphrase(SecretString::new("wrong-pass")),
                &secrets
            ),
            Err(VaultStoreError::Sealed)
        ));
        assert_eq!(
            std::fs::read(master.path()).expect("master file"),
            master_bytes_before
        );

        // Correct passphrase opens the unchanged vault.json!
        let opened = vault_store
            .open(
                &UnsealSource::LocalMasterPassphrase(pass1.clone()),
                &secrets,
            )
            .expect("opens with master passphrase");
        assert_eq!(opened.keys().count(), 0);

        // Cached in-memory local secret also opens & saves without touching OS keyring.
        vault_store
            .save(
                &opened,
                &[],
                &[UnsealSource::LocalSecret(unlocked.clone())],
                cheap_kdf(),
                &secrets,
            )
            .expect("saves with LocalSecret");
        assert!(
            secrets
                .load_app(AppSecret::VaultLocalUnseal)
                .unwrap()
                .is_none(),
            "saving with LocalSecret must never write plaintext back to OS keyring"
        );

        // Change passphrase: old stops working, new works.
        let pass2 = SecretString::new("new-strong-master-passphrase");
        assert!(matches!(
            master.change_passphrase(&SecretString::new("bad"), &pass2, cheap_kdf()),
            Err(VaultStoreError::Sealed)
        ));
        master
            .change_passphrase(&pass1, &pass2, cheap_kdf())
            .expect("change passphrase");
        assert!(matches!(
            master.unseal_local_secret(&pass1),
            Err(VaultStoreError::Sealed)
        ));
        vault_store
            .open(
                &UnsealSource::LocalMasterPassphrase(pass2.clone()),
                &secrets,
            )
            .expect("opens with new passphrase");

        // Disable migrates local key back to OS keyring and removes vault-local-master.json.
        assert!(matches!(
            master.disable(&pass1, &secrets),
            Err(VaultStoreError::Sealed)
        ));
        master.disable(&pass2, &secrets).expect("disable");
        assert!(!master.is_configured());
        assert!(
            secrets
                .load_app(AppSecret::VaultLocalUnseal)
                .unwrap()
                .is_some()
        );
        vault_store
            .open(&UnsealSource::LocalMachine, &secrets)
            .expect("opens again via OS keyring");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn empty_passphrase_and_tampered_or_newer_master_file_are_rejected() {
        let root = scratch("errors");
        let secrets = MemorySecrets::new();
        let master = LocalMasterStore::at(&root);

        assert!(matches!(
            master.enable(&SecretString::new("   "), cheap_kdf(), &secrets),
            Err(VaultStoreError::EmptySecret { .. })
        ));

        let pass = SecretString::new("valid-passphrase");
        master
            .enable(&pass, cheap_kdf(), &secrets)
            .expect("enabled");

        // Tampered ciphertext fails with Sealed.
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(master.path()).expect("read")).expect("json");
        let mut ct = STANDARD
            .decode(doc["ciphertext"].as_str().expect("ct"))
            .expect("b64");
        ct[0] ^= 0xff;
        doc["ciphertext"] = serde_json::json!(STANDARD.encode(ct));
        std::fs::write(master.path(), serde_json::to_vec(&doc).expect("json")).expect("write");
        assert!(matches!(
            master.unseal_local_secret(&pass),
            Err(VaultStoreError::Sealed)
        ));

        // Newer version reports UnsupportedVersion.
        doc["version"] = serde_json::json!(LOCAL_MASTER_FORMAT_VERSION + 1);
        std::fs::write(master.path(), serde_json::to_vec(&doc).expect("json")).expect("write");
        assert!(matches!(
            master.unseal_local_secret(&pass),
            Err(VaultStoreError::UnsupportedVersion {
                found: 2,
                supported: 1,
                ..
            })
        ));

        // Explicit remove_file cleans up.
        assert!(master.remove_file().expect("remove"));
        assert!(!master.is_configured());
        assert!(!master.remove_file().expect("second remove"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn master_lock_boundary_blocks_stale_keyring_and_refuses_overwrite_or_silent_forget_error() {
        use crate::credentials::SecretError;
        use shellune_core::HostId;

        struct FailingForgetSecrets {
            inner: MemorySecrets,
        }

        impl SecretStore for FailingForgetSecrets {
            fn load_legacy_host(&self, host: HostId) -> Result<Option<SecretString>, SecretError> {
                self.inner.load_legacy_host(host)
            }
            fn forget_legacy_host(&self, host: HostId) -> Result<(), SecretError> {
                self.inner.forget_legacy_host(host)
            }
            fn save_app(&self, which: AppSecret, secret: &SecretString) -> Result<(), SecretError> {
                self.inner.save_app(which, secret)
            }
            fn load_app(&self, which: AppSecret) -> Result<Option<SecretString>, SecretError> {
                self.inner.load_app(which)
            }
            fn forget_app(&self, which: AppSecret) -> Result<(), SecretError> {
                MemorySecrets::unavailable().forget_app(which)
            }
        }

        let root = scratch("boundary");
        let secrets = MemorySecrets::new();
        let vault_store = VaultStore::at(&root);
        let master = vault_store.local_master();

        // Save initial vault with OS keyring local secret.
        vault_store
            .save(
                &VaultContent::new(),
                &[],
                &[UnsealSource::LocalMachine],
                cheap_kdf(),
                &secrets,
            )
            .expect("save initial vault");
        let original_local_secret = secrets
            .load_app(AppSecret::VaultLocalUnseal)
            .unwrap()
            .expect("keyring secret");

        // If forgetting the OS keyring entry fails, enable surfaces the error and rolls back
        // vault-local-master.json instead of silently leaving a stale plaintext keyring entry.
        let failing = FailingForgetSecrets {
            inner: MemorySecrets::new(),
        };
        failing
            .save_app(AppSecret::VaultLocalUnseal, &original_local_secret)
            .expect("seed");
        assert!(matches!(
            master.enable(&SecretString::new("pass-1"), cheap_kdf(), &failing),
            Err(VaultStoreError::SystemStore { .. })
        ));
        assert!(
            !master.is_configured(),
            "vault-local-master.json must be rolled back when keyring cleanup fails"
        );

        // Enable normally.
        let pass = SecretString::new("strong-pass");
        let unlocked = master
            .enable(&pass, cheap_kdf(), &secrets)
            .expect("enable succeeds");
        let master_bytes = std::fs::read(master.path()).expect("master bytes");

        // Re-invoking enable while configured fails with AlreadyExists and never overwrites.
        assert!(matches!(
            master.enable(&SecretString::new("other-pass"), cheap_kdf(), &secrets),
            Err(VaultStoreError::AlreadyExists { .. })
        ));
        assert_eq!(
            std::fs::read(master.path()).expect("master bytes unchanged"),
            master_bytes
        );

        // Even if a stale VaultLocalUnseal reappears in OS keyring, VaultStore::open with
        // UnsealSource::LocalMachine must refuse to bypass vault-local-master.json!
        secrets
            .save_app(AppSecret::VaultLocalUnseal, &unlocked)
            .expect("inject stale keyring secret");
        assert!(matches!(
            vault_store.open(&UnsealSource::LocalMachine, &secrets),
            Err(VaultStoreError::NoLocalSecret)
        ));
        // Opening with the master passphrase still succeeds.
        vault_store
            .open(&UnsealSource::LocalMasterPassphrase(pass), &secrets)
            .expect("opens with master passphrase");

        let _ = std::fs::remove_dir_all(root);
    }
}
