//! The encrypted vault: sealing, opening, tampering, snapshots, re-wrapping
//! and the migration out of a version 1 portable document (R2, R9).
//!
//! Every test works in its own scratch directory and with [`MemorySecrets`],
//! so the credential store of the machine running the tests is never touched
//! and no test needs a passphrase of a real user.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use shellune_core::{
    AuthMethodKind, CredentialId, CredentialMeta, HostConfig, HostId, KeyId, ManagedKeyMeta,
    SecretString, VaultRecordVersion,
};
use shellune_storage::{
    AppSecret, HostKey, HostReference, HostTrust, KdfParams, MemorySecrets, Platform, SecretStore,
    ShelluneData, UnsealSource, VaultContent, VaultCredentialRecord, VaultKeyRecord, VaultStore,
    VaultStoreError,
};

const WEBDAV_PASSWORD: &str = "the webdav account password";
const SYNC_PASSPHRASE: &str = "the one sync passphrase";

fn scratch(name: &str) -> PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "shellune-vault-{name}-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Cheap enough for a debug build; the default cost is exercised by the
/// portable document tests.
fn cheap_kdf() -> KdfParams {
    KdfParams::new(64, 1, 1).expect("valid parameters")
}

fn key_meta(id: KeyId, fingerprint: &str) -> ManagedKeyMeta {
    ManagedKeyMeta::new(
        id,
        "Deploy key",
        "ssh-ed25519",
        format!("ssh-ed25519 AAAA{fingerprint} deploy@laptop"),
        format!("SHA256:{fingerprint}"),
        Some("deploy@laptop".to_owned()),
        VaultRecordVersion::new(1, "device-a"),
    )
}

fn credential_meta(id: CredentialId, name: &str) -> CredentialMeta {
    CredentialMeta::new(
        id,
        name,
        Some("deploy".to_owned()),
        VaultRecordVersion::new(2, "device-a"),
    )
}

/// A host that signs in with the managed key.
fn key_host(key: KeyId, name: &str) -> HostConfig {
    let mut host = HostConfig::new(name, "10.0.0.5", 22, "deploy").expect("host");
    host.set_auth(Some(AuthMethodKind::ManagedKey));
    host.set_managed_key_id(Some(key));
    host
}

/// A host that signs in with a shared credential.
fn password_host(credential: CredentialId, name: &str) -> HostConfig {
    let mut host = HostConfig::new(name, "10.0.0.6", 22, "deploy").expect("host");
    host.set_auth(Some(AuthMethodKind::Password));
    host.set_credential_id(Some(credential));
    host
}

fn trust_entry(byte: u8) -> HostKey {
    let fingerprint = shellune_core::sha256_fingerprint(&[byte; 32]).expect("a digest");
    HostKey::new("ssh-ed25519", fingerprint, format!("public-key-{byte}")).expect("a key")
}

/// A vault with one key, one shared credential, the hosts that use them and
/// one accepted identity. The hosts come along, because the reference mirror
/// is checked against exactly these records.
fn content() -> (VaultContent, Vec<HostConfig>) {
    let key_id = KeyId::new();
    let credential_id = CredentialId::new();
    let hosts = vec![
        key_host(key_id, "build"),
        password_host(credential_id, "web"),
    ];

    let mut vault = VaultContent::new();
    vault
        .insert_key(VaultKeyRecord::new(
            key_meta(key_id, "abc123"),
            SecretString::new("-----BEGIN OPENSSH PRIVATE KEY-----"),
        ))
        .expect("inserts");
    vault
        .insert_credential(VaultCredentialRecord::new(
            credential_meta(credential_id, "Prod login"),
            SecretString::new("hunter2"),
        ))
        .expect("inserts");
    let mut trust = HostTrust::new();
    trust
        .accept("10.0.0.5", 22, &trust_entry(1), 1_700_000_000)
        .expect("trusted");
    vault.set_trust(trust);
    vault.set_references(&HostReference::snapshot(&hosts));
    (vault, hosts)
}

fn file_text(store: &VaultStore) -> String {
    std::fs::read_to_string(store.path()).expect("the vault file is readable")
}

#[test]
fn a_local_machine_vault_round_trips_every_record_without_plaintext() {
    let root = scratch("local-round-trip");
    let store = VaultStore::at(&root);
    let secrets = MemorySecrets::new();
    let (vault, hosts) = content();
    let key_id = vault
        .keys()
        .next()
        .map(|record| record.meta().id())
        .expect("the key");
    let credential_id = vault
        .references()
        .iter()
        .find_map(|reference| reference.credential_id())
        .expect("the credential");
    store
        .save(
            &vault,
            &hosts,
            &[UnsealSource::LocalMachine],
            cheap_kdf(),
            &secrets,
        )
        .expect("saved");

    assert!(store.path().exists(), "vault.json is written");
    let text = file_text(&store);
    assert!(
        !text.contains("hunter2"),
        "no password in the clear: {text}"
    );
    assert!(
        !text.contains("OPENSSH PRIVATE KEY"),
        "no private material in the clear"
    );
    assert!(
        secrets
            .load_app(AppSecret::VaultLocalUnseal)
            .expect("the store works")
            .is_some(),
        "this machine now holds a local unseal secret"
    );

    let opened = store
        .open(&UnsealSource::LocalMachine, &secrets)
        .expect("the local secret opens the vault");
    assert_eq!(
        opened
            .key(key_id)
            .and_then(VaultKeyRecord::private_key)
            .map(|secret| secret.expose().to_owned())
            .as_deref(),
        Some("-----BEGIN OPENSSH PRIVATE KEY-----")
    );
    assert_eq!(
        opened
            .credential(credential_id)
            .and_then(VaultCredentialRecord::secret)
            .map(|secret| secret.expose().to_owned())
            .as_deref(),
        Some("hunter2")
    );
    assert_eq!(opened.references(), vault.references());
    assert_eq!(opened.trust().entries().len(), 1);

    // None of the passphrase secrets open a vault sealed without them.
    assert!(matches!(
        store.open(
            &UnsealSource::WebDavPassword(SecretString::new(WEBDAV_PASSWORD)),
            &secrets
        ),
        Err(VaultStoreError::Sealed)
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_four_secrets_seal_their_own_scenarios_and_a_rewrap_retires_the_old_one() {
    let root = scratch("four-secrets");
    let store = VaultStore::at(&root);
    let secrets = MemorySecrets::new();
    let (vault, hosts) = content();

    // All four scenarios in one ciphertext: this machine's own secret, the
    // WebDAV password, and the sync passphrase of a passwordless WebDAV.
    store
        .save(
            &vault,
            &hosts,
            &[
                UnsealSource::LocalMachine,
                UnsealSource::WebDavPassword(SecretString::new(WEBDAV_PASSWORD)),
                UnsealSource::SyncPassphrase(SecretString::new(SYNC_PASSPHRASE)),
            ],
            cheap_kdf(),
            &secrets,
        )
        .expect("saved");
    let vault_id = store
        .read_cipher()
        .expect("reads")
        .expect("present")
        .vault_id()
        .to_owned();

    for source in [
        UnsealSource::LocalMachine,
        UnsealSource::WebDavPassword(SecretString::new(WEBDAV_PASSWORD)),
        UnsealSource::SyncPassphrase(SecretString::new(SYNC_PASSPHRASE)),
    ] {
        let opened = store.open(&source, &secrets).expect("each source opens");
        assert_eq!(opened.credentials().count(), 1);
    }
    assert!(matches!(
        store.open(
            &UnsealSource::WebDavPassword(SecretString::new("wrong password")),
            &secrets
        ),
        Err(VaultStoreError::Sealed)
    ));
    assert!(matches!(
        store.open(
            &UnsealSource::SyncPassphrase(SecretString::new("wrong passphrase")),
            &secrets
        ),
        Err(VaultStoreError::Sealed)
    ));

    // The WebDAV password changes: the vault is re-sealed for the new one, the
    // identity stays, and the old password is gone with its wrap.
    store
        .save(
            &vault,
            &hosts,
            &[UnsealSource::WebDavPassword(SecretString::new(
                "a newer password",
            ))],
            cheap_kdf(),
            &secrets,
        )
        .expect("re-wrapped");
    assert_eq!(
        store
            .read_cipher()
            .expect("reads")
            .expect("present")
            .vault_id(),
        vault_id,
        "a re-save keeps the identity the wraps are bound to"
    );
    assert!(
        matches!(
            store.open(
                &UnsealSource::WebDavPassword(SecretString::new(WEBDAV_PASSWORD)),
                &secrets
            ),
            Err(VaultStoreError::Sealed)
        ),
        "the old password opened its wrap, which is gone"
    );
    store
        .open(
            &UnsealSource::WebDavPassword(SecretString::new("a newer password")),
            &secrets,
        )
        .expect("the new password opens the vault");
    assert!(
        matches!(
            store.open(&UnsealSource::LocalMachine, &secrets),
            Err(VaultStoreError::Sealed)
        ),
        "the local wrap was dropped with the re-wrap"
    );

    // An empty passphrase is refused before anything is written.
    let before = std::fs::read(store.path()).expect("the ciphertext");
    assert_eq!(
        store.save(
            &vault,
            &hosts,
            &[UnsealSource::SyncPassphrase(SecretString::new("   "))],
            cheap_kdf(),
            &secrets,
        ),
        Err(VaultStoreError::EmptySecret {
            which: "sync passphrase"
        })
    );
    assert_eq!(
        std::fs::read(store.path()).expect("the ciphertext"),
        before,
        "the refused save changed nothing"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failing_system_store_never_costs_the_last_ciphertext() {
    let root = scratch("store-failure");
    let store = VaultStore::at(&root);
    let (vault, hosts) = content();
    let secrets = MemorySecrets::new();
    store
        .save(
            &vault,
            &hosts,
            &[UnsealSource::LocalMachine],
            cheap_kdf(),
            &secrets,
        )
        .expect("saved");
    let before = std::fs::read(store.path()).expect("the ciphertext");

    let broken = MemorySecrets::unavailable();
    assert!(matches!(
        store.save(
            &vault,
            &hosts,
            &[UnsealSource::LocalMachine],
            cheap_kdf(),
            &broken
        ),
        Err(VaultStoreError::SystemStore { .. })
    ));
    assert_eq!(
        std::fs::read(store.path()).expect("the ciphertext"),
        before,
        "the last good file survives the failing store"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A version 1 machine: a host with a remembered password, a host with a
/// remembered key passphrase, and one accepted identity, exported with the
/// sealed password block the version 1 format carries.
fn version_one_document(secrets: &MemorySecrets) -> (ShelluneData, HostId, HostId) {
    use shellune_storage::{ExportOptions, HostBook};

    let mut hosts = HostBook::new();
    let mut web = HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("host");
    web.set_auth(Some(AuthMethodKind::Password));
    web.set_remember_secret(true);
    let web_id = web.id();
    hosts.insert(web).expect("inserted");
    let mut db = HostConfig::new("db", "10.0.0.6", 22, "postgres").expect("host");
    db.set_auth(Some(AuthMethodKind::EncryptedKeyFile));
    db.set_remember_secret(true);
    let db_id = db.id();
    hosts.insert(db).expect("inserted");
    // The version 1 build kept the passwords in the system store; the export
    // that sealed them read them from there.
    secrets.seed_legacy_host(web_id, &SecretString::new("web-password"));
    secrets.seed_legacy_host(db_id, &SecretString::new("key-passphrase"));
    let mut sealed = VaultContent::new();
    sealed.set_host_secret(web_id, SecretString::new("web-password"), "device-a");
    sealed.set_host_secret(db_id, SecretString::new("key-passphrase"), "device-a");
    let mut known_hosts = HostTrust::new();
    known_hosts
        .accept("10.0.0.5", 22, &trust_entry(1), 1_700_000_000)
        .expect("trusted");

    let state = shellune_storage::LocalState {
        hosts,
        known_hosts,
        ..shellune_storage::LocalState::default()
    };
    let mut options = ExportOptions::new(Platform::Macos);
    options.kdf = cheap_kdf();
    options.created_unix = 1_800_000_000;
    let outcome = ShelluneData::export_from_vault(
        &state,
        &options.with_passphrase(SecretString::new(SYNC_PASSPHRASE)),
        Some(&sealed),
        None,
    )
    .expect("exported");
    (outcome.document, web_id, db_id)
}

#[test]
fn a_v1_document_migrates_read_only_and_a_retry_cannot_double_it() {
    let root = scratch("migrate");
    let store = VaultStore::at(&root);
    let secrets = MemorySecrets::new();
    let (document, web_id, db_id) = version_one_document(&secrets);
    let document_path = root.join("backup-v1.json");
    std::fs::create_dir_all(&root).expect("directory");
    let document_bytes = document.to_json().expect("json");
    std::fs::write(&document_path, &document_bytes).expect("write");

    let hosts: Vec<HostConfig> = document.shared().hosts().hosts().to_vec();
    let report = store
        .migrate_from_v1(
            &document,
            Some(&SecretString::new(SYNC_PASSPHRASE)),
            &hosts,
            "device-a",
            &secrets,
        )
        .expect("migrated");
    assert_eq!(report.credentials, 2, "one record per travelling password");
    assert_eq!(report.trust_entries, 1);

    let opened = store
        .open(&UnsealSource::LocalMachine, &secrets)
        .expect("the new vault opens");
    let names: Vec<&str> = opened
        .credentials()
        .map(|record| record.meta().name())
        .collect();
    assert!(names.contains(&"web") && names.contains(&"db"), "{names:?}");
    let secrets_of: Vec<String> = {
        let mut values: Vec<String> = opened
            .credentials()
            .filter_map(|record| record.secret().map(|secret| secret.expose().to_owned()))
            .collect();
        values.sort();
        values
    };
    assert_eq!(
        secrets_of,
        vec!["key-passphrase".to_owned(), "web-password".to_owned()]
    );
    assert_eq!(opened.trust().entries()[0].host(), "10.0.0.5");
    assert!(
        opened.references().is_empty(),
        "binding hosts to the new records is the application's next step"
    );

    // Read-only for everything else: the source file, the old system
    // passwords.
    assert_eq!(
        std::fs::read(&document_path).expect("read"),
        document_bytes,
        "the source document is untouched"
    );
    assert_eq!(
        secrets
            .load_legacy_host(web_id)
            .expect("read")
            .map(|s| s.expose().to_owned()),
        Some("web-password".to_owned()),
        "the old system password is kept by default"
    );
    assert_eq!(
        secrets
            .load_legacy_host(db_id)
            .expect("read")
            .map(|s| s.expose().to_owned()),
        Some("key-passphrase".to_owned())
    );

    // A retry cannot double the records: the vault exists.
    assert_eq!(
        store.migrate_from_v1(
            &document,
            Some(&SecretString::new(SYNC_PASSPHRASE)),
            &hosts,
            "device-a",
            &secrets,
        ),
        Err(VaultStoreError::AlreadyExists { path: store.path() })
    );
    assert_eq!(
        store
            .open(&UnsealSource::LocalMachine, &secrets)
            .expect("opens")
            .credentials()
            .count(),
        2
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A version 2 vault file written by the build before host passwords moved
/// into the vault: one shared credential "Fixture login" (password
/// `fixture-secret`), sealed for the WebDAV password `fixture passphrase`
/// alone, with the cheap test KDF. It pins the cipher format: a build that
/// cannot open it has broken every vault already on disk.
const VERSION_TWO_FIXTURE: &str = r#"{
  "format": "shellune-vault",
  "version": 2,
  "cipher": {
    "vault_id": "a3950f53c64dcce9097c1d702d4f7622",
    "wraps": [
      {
        "kind": "passphrase",
        "purpose": "web_dav_password",
        "kdf": {
          "algorithm": "argon2id",
          "memory_kib": 64,
          "iterations": 1,
          "parallelism": 1
        },
        "salt": "BSyCQIo0/C65zNC+uwbIfA==",
        "nonce": "41qGrvCDHp5RRTMl",
        "ciphertext": "QB/sXAB8+d0UwHOZGM81pzBdh42ipdNM9ZcKyiVyvvg4Z/h+5e9LOwTY94kN6xpi"
      }
    ],
    "nonce": "P9+gAwSsnft8eAFI",
    "ciphertext": "DGNnv2oX622KsiTg3I3IHJpK54ljbMIrTWTnQ9sMpbc0pl0zhch6DpdtwyRorS4Vv5zTNp0aXlztPJssy5cDdWulpTN3LxaPX/Q2QsHAfVYJV0xURUdLrKGD9X+3017Q7k5WeNlQ1lCzGaTKkw3EOyOFaV1g2zHqXW3YoVxVpKfNEeM3+Beq8eiXHs88jqZcWXXaq2eBfqA+PJXyC30zbhDTq5CGuLW5NYEU1/Q9bXhe7j+W/dfZ5tut1q2o9O4RhaXroSvY/aO0AiRrFamixXRSJrezI8WqjYrrLN2TfehoLUXFUivoxEyKwPIngzClvey2tBwz7YYEVe2eqd86LUlps4FyJIYMkmV0vxPyi2iRDOEe77RAWRCHDpJQbgAhYPBCFg4s1DE+QsowRmIbCJYQWZ1Cg//8WhmJloTOfhFV6yGVA/3YFCXg1bYzX/agyhW4rtYNyolV3b1BWtMIXsEkFqGA2FmouFopleKOtAqJhaAQabDw+0YbQ3hHiydbUlPyJW61pirxf7OUcDcSo8/cDfvyCI6lRBNpJA=="
  }
}"#;

const FIXTURE_PASSPHRASE: &str = "fixture passphrase";
const FIXTURE_CREDENTIAL: &str = "6f1c2a9e-5b7d-4c3e-9a1f-2d8e7b6c5a40";

fn file_version(store: &VaultStore) -> u64 {
    let document: serde_json::Value = serde_json::from_str(&file_text(store)).expect("json");
    document["version"].as_u64().expect("a version")
}

#[test]
fn a_version_two_file_of_the_earlier_build_still_opens_and_stays_two_without_host_passwords() {
    let root = scratch("version-two");
    std::fs::create_dir_all(&root).expect("scratch");
    let store = VaultStore::at(&root);
    std::fs::write(store.path(), VERSION_TWO_FIXTURE).expect("write");
    let secrets = MemorySecrets::new();
    let source = UnsealSource::WebDavPassword(SecretString::new(FIXTURE_PASSPHRASE));

    let opened = store
        .open(&source, &secrets)
        .expect("a version 2 file opens");
    let credential: CredentialId =
        serde_json::from_str(&format!("\"{FIXTURE_CREDENTIAL}\"")).expect("id");
    assert_eq!(
        opened
            .credential(credential)
            .and_then(VaultCredentialRecord::secret)
            .map(|secret| secret.expose().to_owned())
            .as_deref(),
        Some("fixture-secret")
    );
    assert!(!opened.has_host_secret_records());

    // Saved again without host passwords, it is still a file an older build reads.
    store
        .save(
            &opened,
            &[],
            std::slice::from_ref(&source),
            cheap_kdf(),
            &secrets,
        )
        .expect("saved");
    assert_eq!(file_version(&store), 2);

    let mut with_host = opened;
    let host = HostId::new();
    with_host.set_host_secret(host, SecretString::new("pw"), "device-a");
    store
        .save(
            &with_host,
            &[],
            std::slice::from_ref(&source),
            cheap_kdf(),
            &secrets,
        )
        .expect("saved");
    assert_eq!(file_version(&store), 3);
    let reopened = store.open(&source, &secrets).expect("opens");
    assert_eq!(
        reopened
            .host_secret(host)
            .map(|secret| secret.expose().to_owned())
            .as_deref(),
        Some("pw")
    );
    assert!(
        reopened
            .credential(credential)
            .and_then(VaultCredentialRecord::secret)
            .is_some()
    );
    let _ = std::fs::remove_dir_all(&root);
}
