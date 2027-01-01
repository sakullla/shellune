//! The portable data file: export, read back, preview and apply, across machines.
//!
//! Every test works in its own scratch directory and with [`MemorySecrets`], so the
//! credential store of the machine running the tests is never touched.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use shellune_core::{
    AuthMethodKind, ConnectionRecord, Endpoint, ForwardBook, ForwardRule, GroupBook, GroupPath,
    HostConfig, HostId, SecretString, SerialConfig, SnippetBook,
};
use shellune_storage::{
    ApplyMode, ExportOptions, GroupStore, HostBook, HostKey, HostStore, HostTrust, KdfParams,
    KeymapEntry, KeymapPreferences, LocalData, LocalState, MemorySecrets, PORTABLE_VAULT_VERSION,
    PORTABLE_VERSION, Platform, PlatformField, PortableError, Preferences, PreferencesStore,
    ShelluneData, TrustConflict, UnsealSource, VaultCipher, VaultContent, VaultCredentialRecord,
    VaultStore,
};

const PASSWORD: &str = "correct-horse-battery-staple";
const PASSPHRASE: &str = "a passphrase of my own";
const DEVICE: &str = "device-a";

fn scratch(name: &str) -> PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "shellune-portable-{name}-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Cheap enough for a debug build; the default cost is exercised once.
fn cheap_kdf() -> KdfParams {
    KdfParams::new(64, 1, 1).expect("valid parameters")
}

fn options(platform: Platform) -> ExportOptions {
    let mut options = ExportOptions::new(platform);
    options.kdf = cheap_kdf();
    options.created_unix = 1_800_000_000;
    options
}

fn with_passphrase(platform: Platform) -> ExportOptions {
    options(platform).with_passphrase(SecretString::new(PASSPHRASE))
}

fn trust_key(byte: u8) -> HostKey {
    let fingerprint = shellune_core::sha256_fingerprint(&[byte; 32]).expect("a digest");
    HostKey::new("ssh-ed25519", fingerprint, format!("public-key-{byte}")).expect("a key")
}

struct Fixture {
    state: LocalState,
    password_host: HostId,
    key_host: HostId,
    serial: HostId,
}

/// A machine with one of everything: a host with a remembered password, a host
/// with a key file and a remembered passphrase, a serial port, a group, a rule, a
/// saved command, a trusted identity and some preferences.
fn windows_machine() -> Fixture {
    let mut hosts = HostBook::new();
    let mut web = HostConfig::new("web", "10.0.0.5", 22, "deploy").expect("host");
    web.set_auth(Some(AuthMethodKind::Password));
    web.set_remember_secret(true);
    web.set_allow_mcp(true);
    web.set_group_path(Some(GroupPath::parse("Prod").expect("path")));
    let password_host = web.id();
    hosts.insert(web).expect("inserted");

    let mut db = HostConfig::new("db", "10.0.0.6", 22, "postgres").expect("host");
    db.set_auth(Some(AuthMethodKind::EncryptedKeyFile));
    db.set_identity_file(Some(r"C:\Users\me\.ssh\db_ed25519"));
    db.set_remember_secret(true);
    let key_host = db.id();
    hosts.insert(db).expect("inserted");

    let serial = SerialConfig::new("console", "COM3").expect("serial");
    let serial_id = serial.id();
    hosts
        .insert_connection(ConnectionRecord::Serial(serial))
        .expect("inserted");
    hosts
        .record_connection(password_host, 1_700_000_100)
        .expect("recorded");
    hosts.set_favorite(key_host, true).expect("marked");

    let groups = GroupBook::from_paths([GroupPath::parse("Prod").expect("path")]).expect("tree");
    let mut forwards = ForwardBook::new();
    forwards
        .insert(ForwardRule::local(
            password_host,
            Endpoint::loopback(15432).expect("endpoint"),
            Endpoint::new("db.internal", 5432).expect("endpoint"),
        ))
        .expect("rule");
    let mut snippets = SnippetBook::new();
    snippets.create("disk", "df -h").expect("snippet");
    let mut known_hosts = HostTrust::new();
    known_hosts
        .accept("10.0.0.5", 22, &trust_key(1), 1_700_000_000)
        .expect("trusted");

    let mut keymap = KeymapPreferences::default();
    keymap.set_for_platform(
        "windows",
        vec![KeymapEntry::new(
            "palette.open",
            "shell",
            Some("ctrl-alt-p".to_owned()),
        )],
    );
    let preferences = Preferences {
        theme: Some("dark".to_owned()),
        language: Some("zh".to_owned()),
        text_size: Some(115),
        terminal_font_size: Some(15.0),
        keymap: Some(keymap),
        ..Preferences::default()
    };

    Fixture {
        state: LocalState {
            hosts,
            groups,
            forwards,
            snippets,
            known_hosts,
            preferences,
            notes: shellune_core::NoteBook::new(),
            ai_providers: shellune_core::AiProviderBook::new(),
        },
        password_host,
        key_host,
        serial: serial_id,
    }
}

/// The vault of the machine of `fixture`: both remembered passwords, as the
/// application keeps them.
fn vault_for(fixture: &Fixture) -> VaultContent {
    let mut vault = VaultContent::new();
    vault.set_host_secret(fixture.password_host, SecretString::new(PASSWORD), DEVICE);
    vault.set_host_secret(
        fixture.key_host,
        SecretString::new("key-passphrase-123"),
        DEVICE,
    );
    vault
}

/// The live password the vault holds for host.
fn password_in(vault: &VaultContent, host: HostId) -> Option<String> {
    vault
        .host_secret(host)
        .map(|secret| secret.expose().to_owned())
}

/// The same data on a machine whose credential store holds no password for it.
fn without_saved_passwords(state: &LocalState) -> LocalState {
    let mut state = state.clone();
    for record in state.hosts.records() {
        if let ConnectionRecord::Ssh(mut host) = record
            && host.remembers_secret()
        {
            let id = host.id();
            host.set_remember_secret(false);
            state.hosts.update(host, id).expect("updated");
        }
    }
    state
}

fn save_state(root: &Path, state: &LocalState) {
    HostStore::at(root).save(&state.hosts).expect("hosts");
    GroupStore::at(root).save(&state.groups).expect("groups");
    shellune_storage::ForwardStore::at(root)
        .save(&state.forwards)
        .expect("forwards");
    shellune_storage::SnippetStore::at(root)
        .save(&state.snippets)
        .expect("snippets");
    shellune_storage::TrustStore::at(root)
        .save(&state.known_hosts)
        .expect("trust");
    PreferencesStore::at(root)
        .save(&state.preferences)
        .expect("preferences");
    shellune_storage::NoteStore::at(root)
        .save(&state.notes)
        .expect("notes");
    shellune_storage::AiProviderStore::at(root)
        .save(&state.ai_providers)
        .expect("ai_providers");
}

/// Every file in a directory tree, with its bytes, for "nothing changed" checks.
fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return files;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            files.extend(tree(&path));
        } else {
            files.push((path.clone(), std::fs::read(&path).expect("readable")));
        }
    }
    files.sort();
    files
}

#[test]
fn a_document_round_trips_through_json_and_onto_another_machine() {
    let fixture = windows_machine();
    let outcome =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported");
    let document = outcome.document;
    assert!(!document.has_secrets());
    assert_eq!(document.source_platform(), "windows");
    assert_eq!(document.version(), 1);
    assert_eq!(document.created_unix(), 1_800_000_000);

    let bytes = document.to_json().expect("encoded");
    let text = String::from_utf8(bytes.clone()).expect("utf-8");
    assert!(text.contains("\"format\": \"shellune-data\""), "{text}");
    let read = ShelluneData::from_json(&bytes).expect("read back");
    assert_eq!(read, document);

    // A fresh Windows machine ends up with the same data, except that no record
    // remembers a password: none was saved in its credential store.
    let root = scratch("round-trip");
    let data = LocalData::at(&root);
    let empty = data.load().expect("an empty directory is empty data");
    assert!(empty.is_empty());
    let plan = read
        .plan(&empty, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned");
    assert_eq!(plan.hosts().added, 3);
    assert_eq!(plan.groups().added, 1);
    assert_eq!(plan.forwards().added, 1);
    assert_eq!(plan.snippets().added, 1);
    assert_eq!(plan.known_hosts().added, 1);
    assert!(plan.preferences_changed());
    assert!(plan.fallbacks().is_empty(), "{:?}", plan.fallbacks());
    let applied = plan.apply(&data, "import").expect("applied");
    assert_eq!(applied.files_written.len(), 6);
    let loaded = data.load().expect("loads");
    let expected = without_saved_passwords(&fixture.state);
    assert_eq!(loaded, expected);
    assert_eq!(applied.state, expected);
    assert!(loaded.hosts.is_favorite(fixture.key_host));
    assert_eq!(loaded.hosts.recents().len(), 1);
    assert!(
        loaded
            .hosts
            .host(fixture.password_host)
            .is_some_and(HostConfig::allow_mcp),
        "MCP host authorization travels with backups and imports (R6)"
    );
    assert!(
        !loaded
            .hosts
            .host(fixture.key_host)
            .is_some_and(HostConfig::allow_mcp),
        "hosts without authorization stay unauthorized after import"
    );

    // Applying the same document again changes nothing and writes nothing.
    let again = read
        .plan(&loaded, Platform::Windows, ApplyMode::Merge, None)
        .expect("planned");
    assert!(again.is_empty(), "{again:?}");
    let before = tree(&root);
    let outcome = again.apply(&data, "import").expect("nothing to do");
    assert!(outcome.snapshot.is_none());
    assert_eq!(tree(&root), before);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn sealed_passwords_are_restored_into_the_credential_store_with_the_right_passphrase() {
    let fixture = windows_machine();
    let secrets = vault_for(&fixture);
    let outcome = ShelluneData::export_from_vault(
        &fixture.state,
        &with_passphrase(Platform::Windows),
        Some(&secrets),
        None,
    )
    .expect("exported");
    assert_eq!(outcome.secrets_included.len(), 2);
    assert!(outcome.secrets_unreadable.is_empty());
    assert!(outcome.secrets_missing.is_empty());
    let bytes = outcome.document.to_json().expect("encoded");
    let text = String::from_utf8(bytes.clone()).expect("utf-8");
    assert!(!text.contains(PASSWORD), "the password is sealed: {text}");
    assert!(!text.contains("key-passphrase-123"));
    assert!(
        !text.contains(PASSPHRASE),
        "the passphrase is never written"
    );
    assert!(text.contains("argon2id") && text.contains("aes-256-gcm"));

    let read = ShelluneData::from_json(&bytes).expect("read back");
    assert!(read.has_secrets());
    assert_eq!(read.secrets_kdf(), Some(cheap_kdf()));
    let bundle = read
        .open_secrets(&SecretString::new(PASSPHRASE))
        .expect("opened");
    assert_eq!(bundle.len(), 2);
    assert_eq!(
        bundle.get(fixture.password_host).map(SecretString::expose),
        Some(PASSWORD)
    );

    // The new machine's records remember their passwords only once they are saved.
    let mut forgetful = fixture.state.clone();
    let mut web = forgetful
        .hosts
        .host(fixture.password_host)
        .expect("saved")
        .clone();
    web.set_remember_secret(false);
    forgetful
        .hosts
        .update(web, fixture.password_host)
        .expect("updated");
    let root = scratch("secrets");
    let data = LocalData::at(&root);
    save_state(&root, &forgetful);
    let target = MemorySecrets::new();
    let plan = read
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            Some(&bundle),
        )
        .expect("planned");
    assert_eq!(plan.secrets_to_import(), 2);
    // The passwords go into the vault, and the vault is saved as part of the
    // apply: the credential store is asked for the vault's own unseal secret
    // and for no host's entry (R4).
    let store = VaultStore::at(&root);
    let mut vault = VaultContent::new();
    let applied = plan
        .apply_with_vault(&data, &mut vault, DEVICE, "import", &mut |content| {
            store
                .save_records(
                    content,
                    &plan.result().hosts.records(),
                    &[UnsealSource::LocalMachine],
                    cheap_kdf(),
                    &target,
                )
                .map_err(|error| error.to_string())
        })
        .expect("applied");
    assert_eq!(applied.secrets_saved, 2);
    let opened = store
        .open(&UnsealSource::LocalMachine, &target)
        .expect("the new vault opens");
    assert_eq!(
        password_in(&opened, fixture.password_host).as_deref(),
        Some(PASSWORD)
    );
    assert!(
        target
            .accesses()
            .iter()
            .all(|access| !access.is_host_entry()),
        "{:?}",
        target.accesses()
    );
    assert!(target.is_empty(), "no host-<uuid> entry was written");
    let loaded = data.load().expect("loads");
    assert!(
        loaded
            .hosts
            .host(fixture.password_host)
            .expect("saved")
            .remembers_secret()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_wrong_passphrase_or_changed_bytes_fail_alike_and_write_nothing() {
    let fixture = windows_machine();
    let secrets = vault_for(&fixture);
    let document = ShelluneData::export_from_vault(
        &fixture.state,
        &with_passphrase(Platform::Windows),
        Some(&secrets),
        None,
    )
    .expect("exported")
    .document;
    let root = scratch("wrong-passphrase");
    let backup = root.join("backup.json");
    document.write_to(&backup).expect("written");
    let before = tree(&root);

    let read = ShelluneData::read(&backup).expect("read");
    let wrong = read
        .open_secrets(&SecretString::new("not the passphrase"))
        .expect_err("refused");
    assert_eq!(wrong, PortableError::WrongPassphrase);
    assert_eq!(
        wrong.to_string(),
        "the passphrase is wrong or the file is damaged"
    );
    assert_eq!(
        read.open_secrets(&SecretString::new("  "))
            .expect_err("refused"),
        PortableError::EmptyPassphrase
    );

    // Flip one byte of the sealed passwords: same answer as a wrong passphrase.
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&backup).expect("bytes")).expect("json");
    let ciphertext = value["secrets"]["ciphertext"]
        .as_str()
        .expect("ciphertext")
        .to_owned();
    let mut chars: Vec<char> = ciphertext.chars().collect();
    chars[4] = if chars[4] == 'A' { 'B' } else { 'A' };
    value["secrets"]["ciphertext"] = serde_json::Value::String(chars.into_iter().collect());
    let tampered = ShelluneData::from_json(&serde_json::to_vec(&value).expect("json"))
        .expect("the shape is still valid");
    assert_eq!(
        tampered
            .open_secrets(&SecretString::new(PASSPHRASE))
            .expect_err("refused"),
        PortableError::WrongPassphrase
    );
    assert_eq!(tree(&root), before, "nothing was written");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn machine_specific_fields_survive_a_trip_between_windows_and_linux() {
    let fixture = windows_machine();
    let from_windows =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;

    // A Linux machine that never saw these records: the Windows paths are kept
    // and reported, the Linux key bindings are left alone.
    let linux_root = scratch("linux");
    let linux = LocalData::at(&linux_root);
    let mut linux_keymap = KeymapPreferences::default();
    linux_keymap.set_for_platform(
        "linux",
        vec![KeymapEntry::new(
            "terminal.copy",
            "terminal",
            Some("ctrl-shift-c".to_owned()),
        )],
    );
    PreferencesStore::at(&linux_root)
        .save(&Preferences {
            text_size: Some(100),
            keymap: Some(linux_keymap.clone()),
            ..Preferences::default()
        })
        .expect("preferences");
    let plan = from_windows
        .plan(
            &linux.load().expect("loads"),
            Platform::Linux,
            ApplyMode::Merge,
            None,
        )
        .expect("planned");
    assert!(!plan.keymap_changed());
    let mut fields: Vec<(HostId, PlatformField, String)> = plan
        .fallbacks()
        .iter()
        .map(|fallback| (fallback.id, fallback.field, fallback.value.clone()))
        .collect();
    fields.sort_by_key(|(id, _, _)| *id);
    let mut expected = vec![
        (
            fixture.key_host,
            PlatformField::IdentityFile,
            r"C:\Users\me\.ssh\db_ed25519".to_owned(),
        ),
        (
            fixture.serial,
            PlatformField::SerialDevice,
            "COM3".to_owned(),
        ),
    ];
    expected.sort_by_key(|(id, _, _)| *id);
    assert_eq!(fields, expected);
    plan.apply(&linux, "import").expect("applied");
    let mut on_linux = linux.load().expect("loads");
    assert_eq!(on_linux.preferences.keymap, Some(linux_keymap.clone()));
    assert_eq!(
        on_linux.preferences.text_size,
        Some(100),
        "the screen of this machine is not the other one's"
    );
    assert_eq!(on_linux.preferences.theme.as_deref(), Some("dark"));

    // The Linux user points the records at this machine's files and exports on
    // top of the document they started from.
    let mut db = on_linux
        .hosts
        .host(fixture.key_host)
        .expect("saved")
        .clone();
    db.set_identity_file(Some("/home/me/.ssh/db_ed25519"));
    on_linux
        .hosts
        .update(db, fixture.key_host)
        .expect("updated");
    let ConnectionRecord::Serial(mut console) =
        on_linux.hosts.connection(fixture.serial).expect("saved")
    else {
        panic!("still a serial connection");
    };
    console.set_device("/dev/ttyUSB0").expect("device");
    on_linux
        .hosts
        .update_connection(ConnectionRecord::Serial(console), fixture.serial)
        .expect("updated");
    let from_linux = ShelluneData::export_from_vault(
        &on_linux,
        &options(Platform::Linux),
        None,
        Some(&from_windows),
    )
    .expect("exported")
    .document;
    assert_eq!(
        from_linux.platform(Platform::Windows),
        from_windows.platform(Platform::Windows),
        "the Windows section is carried over unchanged"
    );
    let linux_section = from_linux.platform(Platform::Linux).expect("written");
    assert_eq!(
        linux_section.keymap.as_deref(),
        Some(linux_keymap.for_platform("linux"))
    );
    assert_eq!(
        linux_section.hosts[&fixture.key_host]
            .identity_file
            .as_deref(),
        Some("/home/me/.ssh/db_ed25519")
    );

    // Back on Windows, the Windows paths and bindings come back, not the Linux ones.
    let windows_root = scratch("windows");
    let windows = LocalData::at(&windows_root);
    save_state(&windows_root, &fixture.state);
    let plan = from_linux
        .plan(
            &windows.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            None,
        )
        .expect("planned");
    assert!(plan.fallbacks().is_empty(), "{:?}", plan.fallbacks());
    assert!(plan.is_empty(), "nothing changed for Windows: {plan:?}");

    // A Windows machine without these records still gets its own paths.
    let fresh_root = scratch("windows-fresh");
    let fresh = LocalData::at(&fresh_root);
    from_linux
        .plan(
            &LocalState::default(),
            Platform::Windows,
            ApplyMode::Replace,
            None,
        )
        .expect("planned")
        .apply(&fresh, "import")
        .expect("applied");
    let on_windows = fresh.load().expect("loads");
    assert_eq!(
        on_windows
            .hosts
            .host(fixture.key_host)
            .and_then(HostConfig::identity_file),
        Some(r"C:\Users\me\.ssh\db_ed25519")
    );
    let Some(ConnectionRecord::Serial(console)) = on_windows.hosts.connection(fixture.serial)
    else {
        panic!("a serial connection");
    };
    assert_eq!(console.device(), "COM3");
    assert_eq!(
        on_windows
            .preferences
            .keymap
            .as_ref()
            .map(|keymap| keymap.for_platform("windows").to_vec()),
        fixture
            .state
            .preferences
            .keymap
            .as_ref()
            .map(|keymap| keymap.for_platform("windows").to_vec())
    );
    assert_eq!(on_windows.preferences.text_size, Some(115));
    for root in [linux_root, windows_root, fresh_root] {
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn damaged_foreign_and_newer_files_are_refused_and_change_nothing() {
    let fixture = windows_machine();
    let root = scratch("refused");
    save_state(&root, &fixture.state);
    let before = tree(&root);
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let good: serde_json::Value =
        serde_json::from_slice(&document.to_json().expect("json")).expect("json");

    assert!(matches!(
        ShelluneData::from_json(b"{not json").expect_err("refused"),
        PortableError::NotShelluneData { .. }
    ));
    assert!(matches!(
        ShelluneData::from_json(br#"{"version":1,"hosts":[]}"#).expect_err("refused"),
        PortableError::NotShelluneData { .. }
    ));
    assert!(matches!(
        ShelluneData::from_json(b"[1,2]").expect_err("refused"),
        PortableError::NotShelluneData { .. }
    ));

    let mut newer = good.clone();
    newer["version"] = serde_json::json!(3);
    newer["something_new"] = serde_json::json!(true);
    assert_eq!(
        ShelluneData::from_json(&serde_json::to_vec(&newer).expect("json")).expect_err("refused"),
        PortableError::UnsupportedVersion {
            dataset: None,
            found: 3,
            supported: PORTABLE_VAULT_VERSION
        }
    );
    let mut newer_hosts = good.clone();
    newer_hosts["shared"]["hosts"]["version"] = serde_json::json!(9);
    let error = ShelluneData::from_json(&serde_json::to_vec(&newer_hosts).expect("json"))
        .expect_err("refused");
    assert!(matches!(
        error,
        PortableError::UnsupportedVersion {
            dataset: Some("hosts"),
            found: 9,
            ..
        }
    ));
    // The data set is named, so a restore or a sync says which data is newer (R7).
    assert!(error.to_string().contains("hosts"), "{error}");
    assert!(error.is_newer_format());

    let mut damaged = good.clone();
    damaged["shared"]["hosts"]["favorites"] = serde_json::json!([HostId::new().to_string()]);
    assert!(matches!(
        ShelluneData::from_json(&serde_json::to_vec(&damaged).expect("json")).expect_err("refused"),
        PortableError::Corrupt { .. }
    ));
    let mut smuggled = good.clone();
    smuggled["shared"]["preferences"]["password"] = serde_json::json!("hunter2");
    let error = ShelluneData::from_json(&serde_json::to_vec(&smuggled).expect("json"))
        .expect_err("refused");
    assert!(
        matches!(&error, PortableError::Corrupt { reason } if reason.contains("password") && !reason.contains("hunter2")),
        "{error}"
    );
    let mut truncated = serde_json::to_vec(&good).expect("json");
    truncated.truncate(truncated.len() / 2);
    assert!(ShelluneData::from_json(&truncated).is_err());
    let missing = root.join("no-such-backup.json");
    assert!(matches!(
        ShelluneData::read(&missing).expect_err("refused"),
        PortableError::Read { .. }
    ));

    assert_eq!(tree(&root), before, "the local data is untouched");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn merging_keeps_local_records_and_replacing_does_not() {
    let fixture = windows_machine();
    let root = scratch("merge");
    let data = LocalData::at(&root);

    // This machine: the web host under another name, reached later; a host only it
    // has; another identity for the same server.
    let mut local = fixture.state.clone();
    let mut web = local
        .hosts
        .host(fixture.password_host)
        .expect("saved")
        .clone();
    web.set_name("web (old name)").expect("named");
    local
        .hosts
        .update(web, fixture.password_host)
        .expect("updated");
    local
        .hosts
        .record_connection(fixture.password_host, 1_700_000_900)
        .expect("recorded");
    let mine = HostConfig::new("mine", "10.9.9.9", 22, "me").expect("host");
    let mine_id = mine.id();
    local.hosts.insert(mine).expect("inserted");
    local
        .hosts
        .record_connection(mine_id, 1_700_000_500)
        .expect("recorded");
    local.hosts.set_favorite(mine_id, true).expect("marked");
    local.known_hosts = HostTrust::new();
    local
        .known_hosts
        .accept("10.0.0.5", 22, &trust_key(2), 1_600_000_000)
        .expect("trusted");
    local
        .known_hosts
        .accept("10.9.9.9", 22, &trust_key(3), 1_600_000_000)
        .expect("trusted");
    local.snippets = SnippetBook::new();
    local.snippets.create("mine", "uptime").expect("snippet");
    local.preferences.theme = Some("light".to_owned());
    save_state(&root, &local);

    // The document: the fixture, plus a host the machine does not have.
    let mut incoming = fixture.state.clone();
    let new_host = HostConfig::new("new", "10.1.1.1", 22, "ops").expect("host");
    let new_id = new_host.id();
    incoming.hosts.insert(new_host).expect("inserted");
    incoming.preferences.theme = None;
    let document =
        ShelluneData::export_from_vault(&incoming, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;

    let loaded = data.load().expect("loads");
    let merge = document
        .plan(&loaded, Platform::Windows, ApplyMode::Merge, None)
        .expect("planned");
    assert_eq!(merge.mode(), ApplyMode::Merge);
    assert_eq!(merge.source_platform(), "windows");
    assert_eq!(merge.hosts().added, 1, "{merge:?}");
    assert_eq!(merge.hosts().updated, 1);
    assert_eq!(merge.hosts().removed, 0);
    assert_eq!(
        merge.known_hosts(),
        Default::default(),
        "a different identity for the same server does not replace this machine's"
    );
    assert_eq!(
        merge.trust_conflicts(),
        &[TrustConflict {
            host: "10.0.0.5".to_owned(),
            port: 22,
            algorithm: "ssh-ed25519".to_owned(),
            local_fingerprint: trust_key(2).fingerprint,
            document_fingerprint: trust_key(1).fingerprint,
        }]
    );
    assert_eq!(merge.snippets().added, 1);
    assert_eq!(merge.snippets().removed, 0);
    merge.apply(&data, "merge").expect("applied");
    let merged = data.load().expect("loads");
    assert_eq!(
        merged
            .hosts
            .host(fixture.password_host)
            .expect("kept")
            .name(),
        "web"
    );
    assert!(
        merged.hosts.host(mine_id).is_some(),
        "a local-only record is kept"
    );
    assert!(merged.hosts.host(new_id).is_some());
    assert_eq!(
        merged
            .hosts
            .recent_of(fixture.password_host)
            .map(|recent| recent.last_connected_unix()),
        Some(1_700_000_900),
        "the newer connection time wins"
    );
    assert!(merged.hosts.recent_of(mine_id).is_some());
    assert!(merged.hosts.is_favorite(mine_id));
    assert!(merged.hosts.is_favorite(fixture.key_host));
    assert_eq!(
        merged.known_hosts.entries().len(),
        2,
        "identities are combined"
    );
    assert_eq!(
        merged
            .known_hosts
            .entry("10.0.0.5", 22)
            .map(|entry| entry.fingerprint().to_owned()),
        Some(trust_key(2).fingerprint),
        "this machine's identity stays for the same server"
    );
    assert_eq!(merged.snippets.len(), 2);
    assert_eq!(
        merged.preferences.theme.as_deref(),
        Some("light"),
        "a choice the document leaves unset is kept by a merge"
    );

    let replace = document
        .plan(&merged, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned");
    assert_eq!(replace.hosts().removed, 1);
    assert_eq!(replace.known_hosts().removed, 1);
    assert_eq!(replace.known_hosts().updated, 1);
    assert_eq!(replace.trust_conflicts().len(), 1);
    assert_eq!(replace.snippets().removed, 1);
    replace.apply(&data, "replace").expect("applied");
    let replaced = data.load().expect("loads");
    assert!(replaced.hosts.host(mine_id).is_none());
    assert_eq!(replaced.hosts.connection_count(), 4);
    assert_eq!(replaced.known_hosts.entries().len(), 1);
    assert_eq!(
        replaced
            .known_hosts
            .entry("10.0.0.5", 22)
            .map(|entry| entry.fingerprint().to_owned()),
        Some(trust_key(1).fingerprint),
        "a replace takes the document's identity"
    );
    assert_eq!(replaced.snippets.len(), 1);
    assert_eq!(replaced.preferences.theme, None);
    assert_eq!(
        replaced
            .hosts
            .recent_of(fixture.password_host)
            .map(|recent| recent.last_connected_unix()),
        Some(1_700_000_100)
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_version_two_document_carries_the_vault_and_not_the_old_secrets() {
    let fixture = windows_machine();
    let sync_passphrase = SecretString::new("the one sync passphrase");

    // A sealed vault with one shared password and the trust records that
    // travel with it from version 2 on.
    let mut vault = VaultContent::new();
    vault
        .insert_credential(VaultCredentialRecord::new(
            shellune_core::CredentialMeta::new(
                shellune_core::CredentialId::new(),
                "Prod login",
                Some("deploy".to_owned()),
                shellune_core::VaultRecordVersion::new(1, "device-a"),
            ),
            SecretString::new("hunter2"),
        ))
        .expect("inserts");
    let mut trust = HostTrust::new();
    trust
        .accept("10.0.0.5", 22, &trust_key(9), 1_700_000_000)
        .expect("trusted");
    vault.set_trust(trust);
    let cipher = VaultCipher::export_copy(&vault, &sync_passphrase, cheap_kdf()).expect("sealed");

    let mut vault_options = options(Platform::Windows).with_vault(cipher);
    let outcome = ShelluneData::export_from_vault(&fixture.state, &vault_options, None, None)
        .expect("exported");
    let document = outcome.document;
    assert_eq!(document.version(), PORTABLE_VAULT_VERSION);
    assert!(
        document.version() > PORTABLE_VERSION,
        "an older build refuses the document by the version check it already has"
    );
    assert!(document.has_vault());
    assert!(
        !document.has_secrets(),
        "a version 2 document writes no version 1 password block"
    );
    assert!(
        document.shared().known_hosts().is_empty(),
        "the accepted identities are the vault's to guard from version 2 on"
    );
    assert_eq!(outcome.secrets_included.len(), 0);

    // The document round-trips as bytes, and the bytes hold no secret.
    let bytes = document.to_json().expect("json");
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("webdav"), "{text}");
    let back = ShelluneData::from_json(&bytes).expect("reads");
    let opened = back
        .vault()
        .expect("the vault travels")
        .open(&shellune_storage::KeySource::Passphrase {
            purpose: shellune_storage::PassphrasePurpose::SyncPassphrase,
            value: sync_passphrase.clone(),
        })
        .expect("the sync passphrase opens it");
    assert_eq!(opened.credentials().count(), 1);
    assert_eq!(opened.trust().entries().len(), 1);
    let wrong =
        back.vault()
            .expect("the vault travels")
            .open(&shellune_storage::KeySource::Passphrase {
                purpose: shellune_storage::PassphrasePurpose::SyncPassphrase,
                value: SecretString::new("not the passphrase"),
            });
    assert!(
        matches!(wrong, Err(shellune_storage::VaultStoreError::Sealed)),
        "a wrong passphrase does not open the travelling vault"
    );

    // Neither secrets section may travel with the other's version.
    let mut mixed: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    mixed["secrets"] = serde_json::json!({});
    assert!(matches!(
        ShelluneData::from_json(&serde_json::to_vec(&mixed).expect("json")),
        Err(PortableError::Corrupt { .. })
    ));
    let plain =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let mut v1_with_vault: serde_json::Value =
        serde_json::from_slice(&plain.to_json().expect("json")).expect("json");
    v1_with_vault["vault"] = serde_json::json!({});
    assert!(matches!(
        ShelluneData::from_json(&serde_json::to_vec(&v1_with_vault).expect("json")),
        Err(PortableError::Corrupt { .. })
    ));

    // A caller that asks for both secrets sections is refused rather than
    // given a document that silently drops one of them.
    let cipher = VaultCipher::export_copy(&vault, &sync_passphrase, cheap_kdf()).expect("sealed");
    vault_options = options(Platform::Windows).with_vault(cipher);
    vault_options.passphrase = Some(SecretString::new(PASSPHRASE));
    assert!(matches!(
        ShelluneData::export_from_vault(&fixture.state, &vault_options, None, None),
        Err(PortableError::Encrypt { .. })
    ));
}

#[test]
fn a_store_never_loads_a_damaged_newer_or_secret_bearing_file_nor_changes_it() {
    use shellune_storage as st;

    type Step = fn(&Path) -> Result<(), st::PersistError>;
    // How each store writes an empty document of its own, and how it reads one.
    macro_rules! store {
        ($file:expr, $store:ty) => {
            (
                $file,
                (|root| {
                    let store = <$store>::at(root);
                    store.save(&store.load()?)
                }) as Step,
                (|root| <$store>::at(root).load().map(|_| ())) as Step,
            )
        };
    }
    let stores: [(&str, Step, Step); 10] = [
        store!(st::SNIPPETS_FILE_NAME, st::SnippetStore),
        store!(st::NOTES_FILE_NAME, st::NoteStore),
        store!(st::AI_PROVIDERS_FILE_NAME, st::AiProviderStore),
        store!(st::AI_HISTORY_FILE_NAME, st::AiHistoryStore),
        store!(st::MCP_SETTINGS_FILE_NAME, st::McpSettingsStore),
        store!(st::MCP_AUDIT_FILE_NAME, st::McpAuditStore),
        store!(st::MCP_CLIENTS_FILE_NAME, st::ExternalMcpClientStore),
        store!(st::COMMAND_HISTORY_FILE_NAME, st::CommandHistoryStore),
        store!(st::FORWARD_FILE_NAME, st::ForwardStore),
        store!(st::WORKSPACE_FILE_NAME, st::WorkspaceStore),
    ];

    let mut failures = Vec::new();
    for (file, save_empty, load) in stores {
        let root = scratch("refused-store");
        let path = root.join(file);
        save_empty(&root).unwrap_or_else(|error| panic!("{file}: {error}"));
        // The document is complete and loads, so each refusal below is about its one change.
        load(&root).unwrap_or_else(|error| panic!("{file} (unchanged): {error}"));
        let good: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("readable")).expect("json");
        let with = |key: &str, value: serde_json::Value| {
            let mut document = good.clone();
            document[key] = value;
            document.to_string()
        };
        for (case, text, reason) in [
            ("damaged", r#"{"version":1,"#.to_owned(), "is not valid"),
            ("newer", with("version", 99.into()), "uses format 99"),
            (
                "secret",
                with("password", "hunter2".into()),
                "contains the field \"password\", which cannot be stored",
            ),
        ] {
            std::fs::write(&path, &text).expect("written");
            match load(&root).map_err(|error| error.to_string()) {
                Ok(()) => failures.push(format!("{file} ({case}): loaded")),
                Err(error) if error.contains("hunter2") => {
                    failures.push(format!("{file} ({case}): the refusal repeats the secret"));
                }
                Err(error) if !error.contains(reason) => {
                    failures.push(format!(
                        "{file} ({case}): refused for another reason: {error}"
                    ));
                }
                Err(_) => {}
            }
            if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
                failures.push(format!("{file} ({case}): the file was changed"));
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
