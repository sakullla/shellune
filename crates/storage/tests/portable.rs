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
    ApplyMode, ApplyPlan, ExportOptions, GroupStore, HostBook, HostKey, HostSecretState, HostStore,
    HostTrust, KdfParams, KeymapEntry, KeymapPreferences, LocalData, LocalState, MemorySecrets,
    PORTABLE_VAULT_VERSION, PORTABLE_VERSION, Platform, PlatformField, PortableError, Preferences,
    PreferencesStore, SNAPSHOT_LIMIT, ShelluneData, TrustConflict, UnsealSource, VaultCipher,
    VaultContent, VaultCredentialRecord, VaultStore, merge_recent_connections,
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

/// A commit that keeps the vault in memory, for an apply that only needs the
/// files written.
fn keep(_: &VaultContent) -> Result<(), String> {
    Ok(())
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
fn a_document_without_passwords_holds_no_password_at_all() {
    let fixture = windows_machine();
    let secrets = vault_for(&fixture);
    let outcome = ShelluneData::export_from_vault(
        &fixture.state,
        &options(Platform::Windows),
        Some(&secrets),
        None,
    )
    .expect("exported");
    assert!(
        outcome.secrets_included.is_empty(),
        "the store is not read without a passphrase"
    );
    let text = String::from_utf8(outcome.document.to_json().expect("encoded")).expect("utf-8");
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(!text.contains("key-passphrase-123"), "{text}");
    assert!(!text.contains("\"secrets\""), "{text}");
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
fn the_default_key_derivation_seals_and_opens() {
    let fixture = windows_machine();
    let secrets = vault_for(&fixture);
    let mut options = with_passphrase(Platform::Windows);
    options.kdf = KdfParams::default();
    let document = ShelluneData::export_from_vault(&fixture.state, &options, Some(&secrets), None)
        .expect("exported")
        .document;
    assert_eq!(document.secrets_kdf(), Some(KdfParams::default()));
    let bundle = document
        .open_secrets(&SecretString::new(PASSPHRASE))
        .expect("opened");
    assert_eq!(bundle.len(), 2);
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
fn passwords_the_vault_does_not_hold_are_listed_and_no_host_entry_is_read() {
    let fixture = windows_machine();
    // A vault that holds one of the two passwords: the other host was never
    // migrated, and its old system-store entry is not read to fill the gap.
    let legacy = MemorySecrets::new();
    legacy.seed_legacy_host(fixture.key_host, &SecretString::new("key-passphrase-123"));
    let mut partial = VaultContent::new();
    partial.set_host_secret(fixture.password_host, SecretString::new(PASSWORD), DEVICE);
    let outcome = ShelluneData::export_from_vault(
        &fixture.state,
        &with_passphrase(Platform::Windows),
        Some(&partial),
        None,
    )
    .expect("exported");
    assert_eq!(outcome.secrets_included, vec![fixture.password_host]);
    assert_eq!(outcome.secrets_missing, vec![fixture.key_host]);
    assert!(outcome.secrets_unreadable.is_empty());
    assert!(legacy.accesses().is_empty(), "{:?}", legacy.accesses());

    // Without any vault, every remembered password is missing.
    let outcome = ShelluneData::export_from_vault(
        &fixture.state,
        &with_passphrase(Platform::Windows),
        None,
        None,
    )
    .expect("the export still succeeds");
    assert!(outcome.secrets_included.is_empty());
    assert_eq!(
        outcome.secrets_missing,
        vec![fixture.password_host, fixture.key_host]
    );

    let empty = ShelluneData::export_from_vault(
        &fixture.state,
        &options(Platform::Windows).with_passphrase(SecretString::new("")),
        Some(&partial),
        None,
    )
    .expect_err("an empty passphrase is refused");
    assert_eq!(empty, PortableError::EmptyPassphrase);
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
fn a_section_of_an_unknown_platform_is_carried_over_untouched() {
    let fixture = windows_machine();
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let mut value: serde_json::Value =
        serde_json::from_slice(&document.to_json().expect("json")).expect("json");
    value["platforms"]["freebsd"] = serde_json::json!({ "keymap": [], "future_field": 7 });
    value["platforms"]["linux"] =
        serde_json::json!({ "text_size": 90, "future_field": { "nested": true } });
    let base = ShelluneData::from_json(&serde_json::to_vec(&value).expect("json"))
        .expect("an unknown platform and field are not damage");
    let next = ShelluneData::export_from_vault(
        &fixture.state,
        &options(Platform::Windows),
        None,
        Some(&base),
    )
    .expect("exported")
    .document;
    let written: serde_json::Value =
        serde_json::from_slice(&next.to_json().expect("json")).expect("json");
    assert_eq!(
        written["platforms"]["freebsd"],
        value["platforms"]["freebsd"]
    );
    assert_eq!(written["platforms"]["linux"], value["platforms"]["linux"]);
    assert_eq!(
        next.platform_names().collect::<Vec<_>>(),
        vec!["freebsd", "linux", "windows"]
    );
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
fn applying_snapshots_the_previous_files_and_keeps_the_newest_ten() {
    let fixture = windows_machine();
    let root = scratch("snapshots");
    let data = LocalData::at(&root);
    let mut local = fixture.state.clone();
    local.preferences.theme = Some("light".to_owned());
    save_state(&root, &local);
    let previous_hosts = std::fs::read(root.join("hosts.json")).expect("hosts");
    let previous_preferences = std::fs::read(root.join("preferences.json")).expect("prefs");

    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let plan = document
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Replace,
            None,
        )
        .expect("planned");
    assert_eq!(plan.files().collect::<Vec<_>>(), vec!["preferences.json"]);
    let outcome = plan.apply(&data, "Import backup").expect("applied");
    let snapshot = outcome.snapshot.expect("a snapshot was made");
    assert!(snapshot.starts_with(root.join("snapshots")));
    assert!(
        snapshot
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with("-import-backup")),
        "{}",
        snapshot.display()
    );
    assert_eq!(
        std::fs::read(snapshot.join("hosts.json")).expect("copied"),
        previous_hosts
    );
    assert_eq!(
        std::fs::read(snapshot.join("preferences.json")).expect("copied"),
        previous_preferences
    );

    for round in 0..(SNAPSHOT_LIMIT + 2) {
        let mut changed = fixture.state.clone();
        changed.preferences.terminal_font_size = Some(10.0 + round as f32);
        let document =
            ShelluneData::export_from_vault(&changed, &options(Platform::Windows), None, None)
                .expect("exported")
                .document;
        document
            .plan(
                &data.load().expect("loads"),
                Platform::Windows,
                ApplyMode::Merge,
                None,
            )
            .expect("planned")
            .apply(&data, "pull")
            .expect("applied");
    }
    let kept = data.snapshots().list();
    assert_eq!(kept.len(), SNAPSHOT_LIMIT);
    assert!(
        kept.iter()
            .all(|snapshot| snapshot.reason().starts_with("pull"))
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failed_password_save_puts_the_files_back() {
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
    let bundle = document
        .open_secrets(&SecretString::new(PASSPHRASE))
        .expect("opened");

    let root = scratch("secret-failure");
    let data = LocalData::at(&root);
    let mut local = LocalState::default();
    let only = HostConfig::new("only", "10.2.2.2", 22, "me").expect("host");
    local.hosts.insert(only).expect("inserted");
    save_state(&root, &local);
    let before: Vec<(PathBuf, Vec<u8>)> = tree(&root);

    let plan = document
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            Some(&bundle),
        )
        .expect("planned");
    let mut vault = VaultContent::new();
    let error = plan
        .apply_with_vault(&data, &mut vault, DEVICE, "import", &mut |_| {
            Err("the vault could not be written".to_owned())
        })
        .expect_err("the vault cannot be saved");
    let PortableError::Apply {
        restored, snapshot, ..
    } = &error
    else {
        panic!("{error}");
    };
    assert!(restored, "{error}");
    assert!(snapshot.starts_with(root.join("snapshots")));
    assert!(!root.join(shellune_storage::VAULT_FILE_NAME).exists());

    // Without a vault to keep them in, the passwords refuse the whole apply
    // before anything is written.
    assert!(matches!(
        plan.apply(&data, "import"),
        Err(PortableError::Local { .. })
    ));
    let after: Vec<(PathBuf, Vec<u8>)> = tree(&root)
        .into_iter()
        .filter(|(path, _)| !path.starts_with(root.join("snapshots")))
        .collect();
    assert_eq!(after, before, "every data file has its previous bytes");
    assert_eq!(data.load().expect("loads"), local);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_sync_view_ignores_the_time_stamp_and_other_platforms() {
    let fixture = windows_machine();
    let first =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let mut later = options(Platform::Windows);
    later.created_unix += 3_600;
    let second = ShelluneData::export_from_vault(&fixture.state, &later, None, Some(&first))
        .expect("exported")
        .document;
    assert_eq!(
        first.sync_view(Platform::Windows).expect("view"),
        second.sync_view(Platform::Windows).expect("view")
    );
    let reread = ShelluneData::from_json(&second.to_json().expect("json")).expect("read");
    assert_eq!(
        reread.sync_view(Platform::Windows).expect("view"),
        first.sync_view(Platform::Windows).expect("view")
    );
    let mut changed = fixture.state.clone();
    changed.snippets.create("new", "ls").expect("snippet");
    let third = ShelluneData::export_from_vault(&changed, &options(Platform::Windows), None, None)
        .expect("exported")
        .document;
    assert_ne!(
        first.sync_view(Platform::Windows).expect("view"),
        third.sync_view(Platform::Windows).expect("view")
    );
}

#[test]
fn the_core_view_leaves_out_only_the_recent_connections() {
    let fixture = windows_machine();
    let export = |state: &LocalState| {
        ShelluneData::export_from_vault(state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document
    };
    let first = export(&fixture.state);
    // Connecting changes the sync view but not the core view.
    let mut connected = fixture.state.clone();
    connected
        .hosts
        .record_connection(fixture.key_host, 1_700_000_900)
        .expect("recorded");
    connected
        .hosts
        .record_connection(fixture.password_host, 1_700_000_950)
        .expect("recorded");
    let second = export(&connected);
    assert_ne!(
        first.sync_view(Platform::Windows).expect("view"),
        second.sync_view(Platform::Windows).expect("view")
    );
    assert_eq!(
        first.core_view(Platform::Windows).expect("view"),
        second.core_view(Platform::Windows).expect("view")
    );
    let core = String::from_utf8(first.core_view(Platform::Windows).expect("view")).expect("utf-8");
    assert!(!core.contains("recents"), "{core}");
    assert!(core.contains("favorites"), "{core}");
    // Any other change shows in the core view too.
    let mut changed = fixture.state.clone();
    changed.snippets.create("new", "ls").expect("snippet");
    assert_ne!(
        first.core_view(Platform::Windows).expect("view"),
        export(&changed).core_view(Platform::Windows).expect("view")
    );
    let mut moved = fixture.state.clone();
    moved.preferences.text_size = Some(140);
    assert_ne!(
        first.core_view(Platform::Windows).expect("view"),
        export(&moved).core_view(Platform::Windows).expect("view")
    );
}

#[test]
fn recent_connections_merge_by_host_keeping_the_later_one() {
    let fixture = windows_machine();
    let (web, db) = (fixture.password_host, fixture.key_host);
    let mut with_cache = fixture.state.clone();
    let cache_host = HostConfig::new("cache", "10.0.0.7", 22, "redis").expect("host");
    let cache = cache_host.id();
    with_cache.hosts.insert(cache_host).expect("inserted");
    // Here: web at 100 (once before), db at 500 twice.
    let mut here = with_cache.hosts.clone();
    here.record_connection(web, 100).expect("recorded");
    here.record_connection(db, 500).expect("recorded");
    here.record_connection(db, 500).expect("recorded");
    // There: web at 300, db at 500 once, cache at 200.
    let mut there = HostBook::new();
    for record in with_cache.hosts.records() {
        there.insert_connection(record).expect("inserted");
    }
    there.record_connection(web, 300).expect("recorded");
    there.record_connection(db, 500).expect("recorded");
    there.record_connection(cache, 200).expect("recorded");

    let merged = merge_recent_connections(here.recents(), there.recents());
    let seen: Vec<(HostId, u64, u32)> = merged
        .iter()
        .map(|recent| {
            (
                recent.host(),
                recent.last_connected_unix(),
                recent.connections(),
            )
        })
        .collect();
    // Newest first; db at the same time keeps the higher count.
    assert_eq!(seen, vec![(db, 500, 2), (web, 300, 1), (cache, 200, 1)]);
    // The order of the two sides does not matter.
    assert_eq!(
        merge_recent_connections(there.recents(), here.recents()),
        merged
    );

    // A document takes the merged log; an entry whose host is gone is dropped.
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let replaced = document.with_recents(&merged).expect("replaced");
    let hosts: Vec<HostId> = replaced
        .shared()
        .hosts()
        .recents()
        .iter()
        .map(|recent| recent.host())
        .collect();
    assert_eq!(hosts, vec![db, web]);
    assert_eq!(
        replaced.core_view(Platform::Windows).expect("view"),
        document.core_view(Platform::Windows).expect("view")
    );
    assert_eq!(
        replaced.shared().hosts().favorites(),
        document.shared().hosts().favorites()
    );
}

#[test]
fn a_recents_plan_writes_only_the_host_file_after_a_snapshot() {
    let root = scratch("recents-plan");
    let fixture = windows_machine();
    save_state(&root, &fixture.state);
    let data = LocalData::at(&root);
    let local = data.load().expect("loads");
    let before = tree(&root);
    let mut other = local.hosts.clone();
    other
        .record_connection(fixture.key_host, 1_800_000_000)
        .expect("recorded");
    let merged = merge_recent_connections(local.hosts.recents(), other.recents());
    let plan = ApplyPlan::with_recents(&local, Platform::Windows, &merged).expect("planned");
    assert_eq!(plan.files().collect::<Vec<_>>(), vec!["hosts.json"]);
    assert!(plan.hosts().is_empty(), "no record changes");
    let applied = plan.apply(&data, "sync-merge").expect("applied");
    assert_eq!(applied.files_written, vec!["hosts.json"]);
    assert_eq!(applied.secrets_saved, 0, "no password is touched");
    let snapshot = applied.snapshot.expect("a snapshot");
    for (path, bytes) in &before {
        let name = path.file_name().expect("a name");
        assert_eq!(&std::fs::read(snapshot.join(name)).expect("kept"), bytes);
    }
    let after = data.load().expect("loads");
    assert_eq!(
        after
            .hosts
            .recent_of(fixture.key_host)
            .map(|recent| recent.last_connected_unix()),
        Some(1_800_000_000)
    );
    assert_eq!(after.hosts.records(), local.hosts.records());
    assert_eq!(after.hosts.favorites(), local.hosts.favorites());
    assert_eq!(after.preferences, local.preferences);
    assert_eq!(after.known_hosts, local.known_hosts);
    // Planned against data that changed meanwhile, it writes nothing.
    let stale = ApplyPlan::with_recents(&local, Platform::Windows, &merged).expect("planned");
    assert_eq!(
        stale.apply(&data, "sync-merge").unwrap_err(),
        PortableError::Changed
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_document_does_not_say_which_passwords_a_machine_remembers() {
    let fixture = windows_machine();
    let secrets = vault_for(&fixture);
    for options in [
        options(Platform::Windows),
        with_passphrase(Platform::Windows),
    ] {
        let document =
            ShelluneData::export_from_vault(&fixture.state, &options, Some(&secrets), None)
                .expect("exported")
                .document;
        assert!(
            document
                .shared()
                .hosts()
                .records()
                .iter()
                .all(|record| !record.remembers_secret()),
            "the shared records carry no remembered flag"
        );
        let text = String::from_utf8(document.to_json().expect("json")).expect("utf-8");
        assert!(!text.contains("remember_secret"), "{text}");
    }
}

#[test]
fn remembering_a_password_follows_this_machine_not_the_document() {
    let fixture = windows_machine();

    // A document that (as another build could write it) says both hosts remember
    // a password, without sealing any.
    let exported =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let mut value: serde_json::Value =
        serde_json::from_slice(&exported.to_json().expect("json")).expect("value");
    for host in value["shared"]["hosts"]["hosts"]
        .as_array_mut()
        .expect("hosts")
    {
        host["remember_secret"] = serde_json::Value::Bool(true);
    }
    let claiming =
        ShelluneData::from_json(&serde_json::to_vec(&value).expect("bytes")).expect("read");
    assert!(
        claiming
            .shared()
            .hosts()
            .host(fixture.password_host)
            .expect("there")
            .remembers_secret()
    );

    // A machine that has none of these records saves no password and so marks
    // none as remembered, whether merging or replacing.
    for mode in [ApplyMode::Merge, ApplyMode::Replace] {
        let plan = claiming
            .plan(&LocalState::default(), Platform::Windows, mode, None)
            .expect("planned");
        assert_eq!(plan.secrets_to_import(), 0);
        assert!(plan.secrets_to_forget().is_empty());
        assert!(
            plan.result()
                .hosts
                .records()
                .iter()
                .all(|record| !record.remembers_secret()),
            "{mode:?}"
        );
    }

    // A machine that remembers both passwords keeps remembering them, and keeps
    // the passwords, when a document from a machine without them arrives.
    let root = scratch("remember-kept");
    let data = LocalData::at(&root);
    save_state(&root, &fixture.state);
    let mut vault = vault_for(&fixture);
    for mode in [ApplyMode::Merge, ApplyMode::Replace] {
        let plan = exported
            .plan(&data.load().expect("loads"), Platform::Windows, mode, None)
            .expect("planned");
        assert!(plan.is_empty(), "{mode:?}: {plan:?}");
        assert_eq!(plan.hosts(), Default::default());
        plan.apply_with_vault(&data, &mut vault, DEVICE, "pull", &mut keep)
            .expect("applied");
        let loaded = data.load().expect("loads");
        assert!(
            loaded
                .hosts
                .host(fixture.password_host)
                .expect("kept")
                .remembers_secret()
        );
        assert!(
            loaded
                .hosts
                .host(fixture.key_host)
                .expect("kept")
                .remembers_secret()
        );
    }
    assert_eq!(
        password_in(&vault, fixture.password_host).as_deref(),
        Some(PASSWORD),
        "the saved passwords are still there"
    );
    assert!(password_in(&vault, fixture.key_host).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn passwords_nobody_reads_any_more_are_forgotten() {
    let fixture = windows_machine();
    let root = scratch("forget");
    let data = LocalData::at(&root);

    // This machine also has a host only it knows, with a remembered password.
    let mut local = fixture.state.clone();
    let mut mine = HostConfig::new("mine", "10.9.9.9", 22, "me").expect("host");
    mine.set_auth(Some(AuthMethodKind::Password));
    mine.set_remember_secret(true);
    let mine_id = mine.id();
    local.hosts.insert(mine).expect("inserted");
    save_state(&root, &local);
    let mut vault = vault_for(&fixture);
    vault.set_host_secret(mine_id, SecretString::new("mine-password"), DEVICE);

    // The document signs in to the web host with the agent now.
    let mut incoming = fixture.state.clone();
    let mut web = incoming
        .hosts
        .host(fixture.password_host)
        .expect("there")
        .clone();
    web.set_auth(Some(AuthMethodKind::Agent));
    incoming
        .hosts
        .update(web, fixture.password_host)
        .expect("updated");
    let document =
        ShelluneData::export_from_vault(&incoming, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;

    // A merge keeps the local host and its password, and forgets the password
    // the web host no longer uses.
    let merge = document
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            None,
        )
        .expect("planned");
    assert_eq!(merge.secrets_to_forget(), &[fixture.password_host]);
    let outcome = merge
        .apply_with_vault(&data, &mut vault, DEVICE, "merge", &mut keep)
        .expect("applied");
    assert_eq!(outcome.secrets_forgotten, 1);
    assert!(outcome.secrets_not_forgotten.is_empty());
    assert_eq!(
        vault.host_secret_state(fixture.password_host),
        HostSecretState::Tombstoned,
        "the deletion is a tombstone that travels with the vault"
    );
    assert!(password_in(&vault, mine_id).is_some());
    let merged = data.load().expect("loads");
    assert!(
        !merged
            .hosts
            .host(fixture.password_host)
            .expect("kept")
            .remembers_secret()
    );
    assert!(merged.hosts.host(mine_id).expect("kept").remembers_secret());
    assert!(
        merged
            .hosts
            .host(fixture.key_host)
            .expect("kept")
            .remembers_secret()
    );

    // A replace removes the local host, so its password goes with it.
    let replace = document
        .plan(&merged, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned");
    assert_eq!(replace.hosts().removed, 1);
    assert_eq!(replace.secrets_to_forget(), &[mine_id]);
    let replaced = replace
        .apply_with_vault(&data, &mut vault, DEVICE, "replace", &mut keep)
        .expect("applied");
    assert_eq!(replaced.secrets_forgotten, 1);
    assert_eq!(
        vault.host_secret_state(mine_id),
        HostSecretState::Tombstoned
    );
    assert!(data.load().expect("loads").hosts.host(mine_id).is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_plan_is_not_applied_over_data_saved_after_it() {
    let fixture = windows_machine();
    let root = scratch("stale");
    let data = LocalData::at(&root);
    save_state(&root, &LocalState::default());
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exported")
            .document;
    let plan = document
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            None,
        )
        .expect("planned");

    // Something is saved between the preview and the confirmation.
    let mut later = LocalState::default();
    later
        .snippets
        .create("saved later", "uptime")
        .expect("snippet");
    save_state(&root, &later);
    let before = tree(&root);

    let error = plan.apply(&data, "import").expect_err("the data changed");
    assert_eq!(error, PortableError::Changed);
    assert_eq!(
        tree(&root),
        before,
        "nothing was written, not even a snapshot"
    );

    // Planning again from the current data keeps what was saved.
    let again = document
        .plan(
            &data.load().expect("loads"),
            Platform::Windows,
            ApplyMode::Merge,
            None,
        )
        .expect("planned");
    again.apply(&data, "import").expect("applied");
    assert_eq!(data.load().expect("loads").snippets.len(), 2);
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

#[cfg(unix)]
#[test]
fn apply_enforces_private_unix_permissions_on_data_files_and_snapshots() {
    use std::os::unix::fs::PermissionsExt as _;

    let root = scratch("unix-apply-perms");
    let fixture = windows_machine();
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Linux), None, None)
            .expect("exported")
            .document;
    let data = LocalData::at(&root);
    let local = data.load().expect("empty local");
    let plan = document
        .plan(&local, Platform::Linux, ApplyMode::Replace, None)
        .expect("planned");
    let outcome = plan.apply(&data, "import").expect("applied");

    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&root), 0o700, "data directory must be 0o700");
    assert_eq!(
        mode(&root.join(shellune_storage::FILE_NAME)),
        0o600,
        "hosts.json must be 0o600"
    );
    assert_eq!(
        mode(&root.join(shellune_storage::TRUST_FILE_NAME)),
        0o600,
        "known_hosts.json must be 0o600"
    );
    let snapshot_dir = outcome.snapshot.expect("snapshot created");
    assert_eq!(
        mode(&root.join(shellune_storage::SNAPSHOT_DIRECTORY)),
        0o700
    );
    assert_eq!(mode(&snapshot_dir), 0o700);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn write_to_tightens_exported_file_without_changing_user_directory_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let export_dir = scratch("user-export-dir");
    std::fs::create_dir_all(&export_dir).expect("create user export dir");
    std::fs::set_permissions(&export_dir, std::fs::Permissions::from_mode(0o755))
        .expect("set 0o755 on user export dir");

    let fixture = windows_machine();
    let document =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Linux), None, None)
            .expect("exported")
            .document;
    let export_file = export_dir.join("backup.json");
    document.write_to(&export_file).expect("writes backup file");

    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(
        mode(&export_dir),
        0o755,
        "ShelluneData::write_to must NOT chmod a user-chosen export directory to 0o700"
    );
    assert_eq!(
        mode(&export_file),
        0o600,
        "the exported backup file itself must be restricted to 0o600"
    );
    let _ = std::fs::remove_dir_all(&export_dir);
}

#[test]
fn empty_notes_and_ai_providers_stay_omitted_and_legacy_v1_v2_backups_load_cleanly() {
    let fixture = windows_machine();
    let exported =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exports")
            .document;
    let json = String::from_utf8(exported.to_json().expect("encodes")).expect("utf8");
    assert!(
        !json.contains("\"notes\""),
        "empty notes book must be omitted to stay byte-compatible: {json}"
    );
    assert!(
        !json.contains("\"ai_providers\""),
        "empty ai_providers book must be omitted to stay byte-compatible: {json}"
    );

    // Loading a legacy backup JSON with neither field succeeds and yields empty books.
    let parsed = ShelluneData::from_json(json.as_bytes()).expect("legacy json loads");
    assert!(parsed.shared().notes().is_empty());
    assert!(parsed.shared().ai_providers().is_empty());

    // Applying a legacy backup does not corrupt hosts, groups, forwards or snippets.
    let root = scratch("legacy-apply");
    let data = LocalData::at(&root);
    let local = data.load().expect("empty");
    let plan = parsed
        .plan(&local, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned");
    let applied = plan.apply(&data, "legacy-import").expect("applied");
    assert_eq!(applied.state.hosts.connection_count(), 3);
    assert!(applied.state.notes.is_empty());
    assert!(applied.state.ai_providers.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn notes_and_ai_providers_round_trip_through_portable_backup_excluding_device_local_data() {
    use shellune_core::{AiProtocol, NoteScope};
    use shellune_storage::{
        AiHistoryBook, AiHistoryMessage, AiHistoryStore, McpSettings, McpSettingsStore,
    };

    let src = scratch("notes-ai-src");
    let dst = scratch("notes-ai-dst");

    let mut fixture = windows_machine();
    let note_id = fixture
        .state
        .notes
        .create(
            "Nginx Runbook",
            ["ops".to_owned(), "nginx".to_owned()],
            NoteScope::Host {
                host_id: fixture.password_host,
            },
            "```bash\nnginx -t && systemctl reload nginx\n```",
            1_700_000_500,
        )
        .expect("note");
    let provider_id = fixture
        .state
        .ai_providers
        .create(
            "OpenAI",
            AiProtocol::OpenAiResponses,
            "https://api.openai.com/v1/responses",
            "gpt-4.1",
            false,
            true,
        )
        .expect("provider");
    fixture.state.preferences.notes_enabled = Some(false);
    fixture.state.preferences.ai_enabled = Some(false);
    fixture.state.preferences.side_panel_width = Some(460.0);
    fixture.state.preferences.ai_send_on_enter = Some(true);
    fixture.state.preferences.notes_sort = Some("title".to_owned());
    fixture
        .state
        .notes
        .set_pinned(note_id, true, 1_700_000_510)
        .expect("pinned");
    save_state(&src, &fixture.state);

    // Write device-local files on src that MUST NOT travel in ShelluneData.
    let mut history = AiHistoryBook::new();
    let thread_id = history.create_thread("global", 100);
    history.rename_thread(&thread_id, "Local Triage");
    history.push_message_in_scope(
        &thread_id,
        Some("global".to_owned()),
        Some(provider_id),
        AiHistoryMessage::user("local-only prompt", 100).with_context_labels(["Host: web"]),
    );
    AiHistoryStore::at(&src).save(&history).expect("history");
    McpSettingsStore::at(&src)
        .save(&McpSettings::new(true, 39_444).with_approval_timeout_secs(Some(90)))
        .expect("mcp");
    let mut audit_log = shellune_storage::McpAuditLog::new();
    audit_log.push(shellune_storage::McpAuditRecord {
        id: "audit-local-src".to_owned(),
        timestamp_unix: 1_700_000_550,
        caller: "LocalCursor".to_owned(),
        tool_name: "execute_terminal_command".to_owned(),
        target_summary: Some("local-only-audit-target".to_owned()),
        outcome: shellune_storage::McpAuditRecordOutcome::Approved,
        duration_ms: 18,
        error_summary: None,
        high_risk: false,
    });
    shellune_storage::McpAuditStore::at(&src)
        .save(&audit_log)
        .expect("mcp audit");

    let loaded_src = LocalData::at(&src).load().expect("loads src");
    let exported =
        ShelluneData::export_from_vault(&loaded_src, &options(Platform::Linux), None, None)
            .expect("exports")
            .document;
    let json = String::from_utf8(exported.to_json().expect("encodes")).expect("utf8");
    assert!(json.contains("Nginx Runbook"), "{json}");
    assert!(
        json.contains("https://api.openai.com/v1/responses"),
        "{json}"
    );
    assert!(json.contains("openai_responses"), "{json}");
    assert!(!json.contains("local-only prompt"), "history excluded");
    assert!(!json.contains("Local Triage"), "thread title excluded");
    assert!(!json.contains("39444"), "mcp config excluded");
    assert!(
        !json.contains("local-only-audit-target"),
        "mcp audit excluded"
    );
    assert!(!json.contains("LocalCursor"), "mcp audit caller excluded");
    assert!(!json.contains("notes_enabled"), "R1 toggle excluded");
    assert!(!json.contains("ai_enabled"), "R1 toggle excluded");
    assert!(
        !json.contains("side_panel_width"),
        "side_panel_width excluded"
    );
    assert!(
        !json.contains("ai_send_on_enter"),
        "ai_send_on_enter excluded"
    );
    assert!(!json.contains("notes_sort"), "notes_sort excluded");
    assert!(
        json.contains("\"pinned\": true"),
        "pinned travels in portable backup"
    );

    // Pre-seed device-local settings on dst and verify import preserves them.
    PreferencesStore::at(&dst)
        .save(&Preferences {
            notes_enabled: Some(true),
            ai_enabled: Some(true),
            side_panel_width: Some(330.0),
            ai_send_on_enter: Some(false),
            notes_sort: Some("updated".to_owned()),
            ..Preferences::default()
        })
        .expect("dst prefs");
    McpSettingsStore::at(&dst)
        .save(&McpSettings::new(false, 0))
        .expect("dst mcp");

    let dst_data = LocalData::at(&dst);
    let dst_local = dst_data.load().expect("loads dst");
    let plan = exported
        .plan(&dst_local, Platform::Linux, ApplyMode::Replace, None)
        .expect("planned");
    assert_eq!(plan.notes().added, 1);
    assert_eq!(plan.ai_providers().added, 1);
    let applied = plan.apply(&dst_data, "import").expect("applied");
    assert_eq!(
        applied.state.notes.get(note_id).expect("note").title(),
        "Nginx Runbook"
    );
    assert!(applied.state.notes.get(note_id).expect("note").pinned());
    assert_eq!(
        applied
            .state
            .ai_providers
            .get(provider_id)
            .expect("provider")
            .protocol(),
        AiProtocol::OpenAiResponses
    );
    // Device-local preferences on dst were preserved.
    assert_eq!(applied.state.preferences.notes_enabled, Some(true));
    assert_eq!(applied.state.preferences.ai_enabled, Some(true));
    assert_eq!(applied.state.preferences.side_panel_width, Some(330.0));
    assert_eq!(applied.state.preferences.ai_send_on_enter, Some(false));
    assert_eq!(
        applied.state.preferences.notes_sort.as_deref(),
        Some("updated")
    );
    // Device-local history, mcp settings, & mcp audit log on dst were untouched.
    assert!(AiHistoryStore::at(&dst).load().expect("loads").is_empty());
    assert!(!McpSettingsStore::at(&dst).load().expect("loads").enabled);
    assert!(
        shellune_storage::McpAuditStore::at(&dst)
            .load()
            .expect("loads")
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&dst);
}

#[test]
fn portable_merge_preserves_note_templates_and_ai_provider_models_rules_and_slash_templates() {
    let src = scratch("portable-t1-merge-src");
    let dst = scratch("portable-t1-merge-dst");
    let mut src_fixture = windows_machine();
    let provider_src = src_fixture
        .state
        .ai_providers
        .create(
            "OpenAI",
            shellune_core::AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1",
            "gpt-4.1",
            false,
            true,
        )
        .expect("provider");
    src_fixture
        .state
        .ai_providers
        .set_provider_models(
            provider_src,
            ["gpt-4.1-mini".to_owned(), "o3-mini".to_owned()],
        )
        .expect("models");
    src_fixture
        .state
        .ai_providers
        .set_provider_options(
            provider_src,
            Some(0.25),
            Some(4096),
            Some(shellune_core::AiReasoningEffort::Medium),
        )
        .expect("options");
    src_fixture
        .state
        .ai_providers
        .set_global_system_prompt(Some("Global rule from backup".to_owned()))
        .expect("global rule");
    src_fixture
        .state
        .ai_providers
        .set_host_system_prompt(src_fixture.password_host, "Backup host rule")
        .expect("host rule");
    let slash_src = src_fixture
        .state
        .ai_providers
        .create_slash_template("triage", "Triage", "Inspect logs first.")
        .expect("slash");
    let tpl_src = src_fixture
        .state
        .notes
        .create_template(
            "Postmortem",
            "Incident: {{service}}",
            ["ops".to_owned()],
            "## Summary\n",
        )
        .expect("note template");
    save_state(&src, &src_fixture.state);

    // Pre-seed dst with its own local template, host rule, and slash template.
    let mut dst_state = LocalState::default();
    let local_host = shellune_core::HostId::new();
    dst_state
        .ai_providers
        .set_host_system_prompt(local_host, "Local host rule")
        .expect("local host rule");
    let slash_local = dst_state
        .ai_providers
        .create_slash_template("disk", "Disk Check", "Run df -h.")
        .expect("local slash");
    let tpl_local = dst_state
        .notes
        .create_template("Local Checklist", "Check", [], "- [ ] verify\n")
        .expect("local note template");
    save_state(&dst, &dst_state);

    let loaded_src = LocalData::at(&src).load().expect("loads src");
    let exported =
        ShelluneData::export_from_vault(&loaded_src, &options(Platform::Linux), None, None)
            .expect("exports")
            .document;

    let dst_data = LocalData::at(&dst);
    let dst_local = dst_data.load().expect("loads dst");
    let applied = exported
        .plan(&dst_local, Platform::Linux, ApplyMode::Merge, None)
        .expect("plans merge")
        .apply(&dst_data, "merge")
        .expect("applies merge");

    // Both local and incoming NoteBook.templates survive ApplyMode::Merge.
    assert!(applied.state.notes.get_template(&tpl_src).is_some());
    assert!(applied.state.notes.get_template(&tpl_local).is_some());

    // Provider models, options, global rule, both host rules, and both slash templates survive.
    let p = applied
        .state
        .ai_providers
        .get(provider_src)
        .expect("provider merged");
    assert_eq!(p.models(), &["gpt-4.1-mini", "o3-mini"]);
    assert_eq!(p.temperature(), Some(0.25));
    assert_eq!(p.max_output_limit(), Some(4096));
    assert_eq!(
        p.reasoning_effort(),
        Some(shellune_core::AiReasoningEffort::Medium)
    );
    assert_eq!(
        applied.state.ai_providers.global_system_prompt(),
        Some("Global rule from backup")
    );
    assert_eq!(
        applied
            .state
            .ai_providers
            .host_system_prompt(src_fixture.password_host),
        Some("Backup host rule")
    );
    assert_eq!(
        applied.state.ai_providers.host_system_prompt(local_host),
        Some("Local host rule")
    );
    assert!(
        applied
            .state
            .ai_providers
            .get_slash_template(&slash_src)
            .is_some()
    );
    assert!(
        applied
            .state
            .ai_providers
            .get_slash_template(&slash_local)
            .is_some()
    );

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&dst);
}

#[test]
fn portable_rejects_corrupt_higher_version_and_secret_keys_in_notes_and_ai_providers() {
    let fixture = windows_machine();
    let base =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Linux), None, None)
            .expect("exports")
            .document;
    let base_val: serde_json::Value =
        serde_json::from_slice(&base.to_json().expect("json")).expect("value");

    // Higher notes version -> UnsupportedVersion
    let mut future_notes = base_val.clone();
    future_notes["shared"]["notes"] = serde_json::json!({ "version": 9, "notes": [] });
    assert!(matches!(
        ShelluneData::from_json(&serde_json::to_vec(&future_notes).expect("json")),
        Err(PortableError::UnsupportedVersion { found: 9, .. })
    ));

    // Higher ai_providers version -> UnsupportedVersion
    let mut future_ai = base_val.clone();
    future_ai["shared"]["ai_providers"] = serde_json::json!({ "version": 8, "providers": [] });
    assert!(matches!(
        ShelluneData::from_json(&serde_json::to_vec(&future_ai).expect("json")),
        Err(PortableError::UnsupportedVersion { found: 8, .. })
    ));

    // Secret key injected in notes -> Corrupt without leaking value
    let mut secret_notes = base_val.clone();
    secret_notes["shared"]["notes"] = serde_json::json!({
        "version": 1,
        "notes": [{
            "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
            "title": "bad",
            "body": "ok",
            "password": "do-not-leak-password"
        }]
    });
    let err = ShelluneData::from_json(&serde_json::to_vec(&secret_notes).expect("json"))
        .expect_err("secret key rejected")
        .to_string();
    assert!(err.contains("password"), "{err}");
    assert!(!err.contains("do-not-leak-password"), "{err}");

    // Secret key injected in ai_providers -> Corrupt without leaking value
    let mut secret_ai = base_val;
    secret_ai["shared"]["ai_providers"] = serde_json::json!({
        "version": 1,
        "providers": [{
            "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
            "name": "OpenAI",
            "protocol": "openai_compatible",
            "base_url": "https://api.openai.com/v1",
            "model": "gpt-4.1",
            "token": "sk-do-not-leak"
        }]
    });
    let err = ShelluneData::from_json(&serde_json::to_vec(&secret_ai).expect("json"))
        .expect_err("token key rejected")
        .to_string();
    assert!(err.contains("token"), "{err}");
    assert!(!err.contains("sk-do-not-leak"), "{err}");
}

#[test]
fn v0_4_56_portable_backup_without_note_pinned_imports_cleanly() {
    let fixture = windows_machine();
    let base =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Linux), None, None)
            .expect("exports")
            .document;
    let mut legacy_val: serde_json::Value =
        serde_json::from_slice(&base.to_json().expect("json")).expect("value");
    legacy_val["source_app_version"] = serde_json::json!("0.4.56");
    legacy_val["shared"]["notes"] = serde_json::json!({
        "version": 1,
        "notes": [{
            "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
            "title": "v0.4.56 Runbook",
            "tags": ["ops"],
            "scope": { "kind": "global" },
            "body": "- [ ] Check disk",
            "updated_unix": 1_700_000_000
        }]
    });
    let doc = ShelluneData::from_json(&serde_json::to_vec(&legacy_val).expect("json"))
        .expect("loads v0.4.56 backup");
    assert_eq!(doc.shared().notes().len(), 1);
    let note = &doc.shared().notes().notes()[0];
    assert_eq!(note.title(), "v0.4.56 Runbook");
    assert!(!note.pinned());
}

#[test]
fn a_data_file_from_a_newer_build_on_this_machine_is_named_with_its_data_set() {
    for (file, dataset) in [
        ("hosts.json", "hosts"),
        ("snippets.json", "snippets"),
        ("groups.json", "groups"),
    ] {
        let root = scratch("local-newer");
        std::fs::create_dir_all(&root).expect("dir");
        let document = r#"{"version":9}"#;
        std::fs::write(root.join(file), document).expect("write");
        let error = LocalData::at(&root).load().expect_err("refused");
        assert_eq!(
            error,
            PortableError::LocalNewer {
                dataset,
                found: 9,
                supported: match dataset {
                    "hosts" => shellune_storage::MAX_FORMAT_VERSION,
                    "snippets" => shellune_core::SNIPPETS_MAX_FORMAT_VERSION,
                    _ => shellune_core::GROUPS_FORMAT_VERSION,
                },
            },
            "{file}"
        );
        assert!(error.is_newer_format());
        assert_eq!(error.dataset(), Some(dataset));
        assert!(error.to_string().contains(dataset), "{error}");
        assert_eq!(
            std::fs::read_to_string(root.join(file)).expect("still there"),
            document,
            "the newer file is left as it was"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn the_ligature_choice_travels_with_the_shared_preferences_and_the_shells_do_not() {
    let local = Preferences {
        terminal_ligatures: Some(true),
        local_shells: Some(vec![shellune_core::LocalShell::new("bash", "/bin/bash")]),
        default_shell: Some("bash".to_owned()),
        last_upload_dir: Some("/tmp/up".to_owned()),
        last_download_dir: Some("/tmp/down".to_owned()),
        ..Preferences::default()
    };
    let shared = shellune_storage::SharedPreferences::from_preferences(&local);
    assert_eq!(shared.terminal_ligatures, Some(true));
    let text = serde_json::to_string(&shared).expect("encodes");
    for local_only in [
        "local_shells",
        "default_shell",
        "last_upload_dir",
        "last_download_dir",
    ] {
        assert!(
            !text.contains(local_only),
            "{local_only} stays on this machine: {text}"
        );
    }
    let mut elsewhere = Preferences::default();
    shared.apply_to(&mut elsewhere, true);
    assert!(elsewhere.terminal_ligatures());
    assert_eq!(
        elsewhere.local_shells(),
        &[] as &[shellune_core::LocalShell]
    );
    assert!(
        !Preferences::default().terminal_ligatures(),
        "ligatures are off by default"
    );
}

#[test]
fn dynamic_format_versions_preserve_legacy_bytes_and_refuse_downgrade_in_portable_documents() {
    let mut fixture = windows_machine();

    // Baseline export without new fields keeps all inner document versions at 1
    // and omits every newly added optional key.
    let legacy_doc =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exports baseline")
            .document;
    let legacy_json = String::from_utf8(legacy_doc.to_json().expect("encodes")).expect("utf-8");
    let legacy_val: serde_json::Value = serde_json::from_str(&legacy_json).expect("json");
    assert_eq!(legacy_val["shared"]["hosts"]["version"], 1);
    assert_eq!(legacy_val["shared"]["forwards"]["version"], 1);
    assert_eq!(legacy_val["shared"]["snippets"]["version"], 1);
    for key in [
        "\"tags\"",
        "\"audio\"",
        "\"auto_start\"",
        "\"send_mode\"",
        "\"line_delay_ms\"",
    ] {
        assert!(!legacy_json.contains(key), "{key} leaked into baseline");
    }

    // Enable HostConfig::tags, RdpConfig::audio, VncConfig::audio,
    // ForwardRule::auto_start, and Snippet::send_mode/line_delay_ms.
    let mut web = fixture
        .state
        .hosts
        .host(fixture.password_host)
        .expect("web")
        .clone();
    web.set_tags(["prod", "eu-west"]).expect("tags");
    fixture
        .state
        .hosts
        .update(web, fixture.password_host)
        .expect("updated host");

    let mut rdp =
        shellune_core::RdpConfig::new("win-box", "10.0.0.20", None::<String>).expect("rdp");
    rdp.set_audio(true);
    let rdp_id = rdp.id();
    fixture
        .state
        .hosts
        .insert_connection(ConnectionRecord::Rdp(rdp))
        .expect("inserted rdp");

    let mut vnc = shellune_core::VncConfig::new("kvm-box", "10.0.0.21").expect("vnc");
    vnc.set_audio(true);
    let vnc_id = vnc.id();
    fixture
        .state
        .hosts
        .insert_connection(ConnectionRecord::Vnc(vnc))
        .expect("inserted vnc");

    let mut rule = fixture.state.forwards.rules()[0].clone();
    rule.set_auto_start(true);
    let rule_id = rule.id();
    fixture.state.forwards.update(rule).expect("updated rule");

    let snippet_id = fixture.state.snippets.snippets()[0].id();
    fixture
        .state
        .snippets
        .set_send_options(
            snippet_id,
            shellune_core::SnippetSendMode::LineByLine,
            Some(350),
        )
        .expect("set send options");

    let upgraded_doc =
        ShelluneData::export_from_vault(&fixture.state, &options(Platform::Windows), None, None)
            .expect("exports upgraded")
            .document;
    let upgraded_bytes = upgraded_doc.to_json().expect("encodes");
    let upgraded_val: serde_json::Value = serde_json::from_slice(&upgraded_bytes).expect("json");
    assert_eq!(
        upgraded_val["shared"]["hosts"]["version"],
        shellune_storage::MAX_FORMAT_VERSION
    );
    assert_eq!(
        upgraded_val["shared"]["forwards"]["version"],
        shellune_core::FORWARD_MAX_FORMAT_VERSION
    );
    assert_eq!(
        upgraded_val["shared"]["snippets"]["version"],
        shellune_core::SNIPPETS_MAX_FORMAT_VERSION
    );

    // Round-trip via ShelluneData::from_json and ApplyMode::Replace onto a clean directory.
    let parsed = ShelluneData::from_json(&upgraded_bytes).expect("reads upgraded");
    let root = scratch("v3-upgraded");
    let data = LocalData::at(&root);
    parsed
        .plan(
            &LocalState::default(),
            Platform::Windows,
            ApplyMode::Replace,
            None,
        )
        .expect("planned")
        .apply(&data, "import")
        .expect("applied");
    let loaded = data.load().expect("loads applied");
    assert_eq!(
        loaded
            .hosts
            .host(fixture.password_host)
            .expect("web")
            .tags(),
        &["prod", "eu-west"]
    );
    assert!(loaded.hosts.connection(rdp_id).expect("rdp").audio());
    assert!(loaded.hosts.connection(vnc_id).expect("vnc").audio());
    assert!(loaded.forwards.rule(rule_id).expect("forward").auto_start());
    let loaded_snippet = loaded.snippets.get(snippet_id).expect("snippet");
    assert_eq!(
        loaded_snippet.send_mode(),
        shellune_core::SnippetSendMode::LineByLine
    );
    assert_eq!(loaded_snippet.line_delay_ms(), 350);

    // Future/newer inner document versions are rejected by portable.rs without downgrade.
    for (dataset, future_version, expected_supported) in [
        (
            "hosts",
            shellune_storage::MAX_FORMAT_VERSION + 1,
            shellune_storage::MAX_FORMAT_VERSION,
        ),
        (
            "forwards",
            shellune_core::FORWARD_MAX_FORMAT_VERSION + 1,
            shellune_core::FORWARD_MAX_FORMAT_VERSION,
        ),
        (
            "snippets",
            shellune_core::SNIPPETS_MAX_FORMAT_VERSION + 1,
            shellune_core::SNIPPETS_MAX_FORMAT_VERSION,
        ),
    ] {
        let mut tampered = upgraded_val.clone();
        tampered["shared"][dataset]["version"] = serde_json::json!(future_version);
        let err = ShelluneData::from_json(&serde_json::to_vec(&tampered).expect("json"))
            .expect_err("newer inner dataset must be refused");
        assert_eq!(
            err,
            PortableError::UnsupportedVersion {
                dataset: Some(dataset),
                found: future_version,
                supported: expected_supported,
            }
        );
    }

    // Local newer forwards.json is also rejected by LocalData::load without overwriting.
    let newer_root = scratch("local-newer-forwards");
    std::fs::create_dir_all(&newer_root).expect("dir");
    let newer_forwards = r#"{"version":3,"rules":[]}"#;
    std::fs::write(newer_root.join("forwards.json"), newer_forwards).expect("write");
    assert_eq!(
        LocalData::at(&newer_root).load().expect_err("refused"),
        PortableError::LocalNewer {
            dataset: "forwards",
            found: 3,
            supported: shellune_core::FORWARD_MAX_FORMAT_VERSION,
        }
    );
    assert_eq!(
        std::fs::read_to_string(newer_root.join("forwards.json")).expect("untouched"),
        newer_forwards
    );

    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(newer_root);
}

#[test]
fn command_history_and_monitor_highlight_preferences_never_enter_portable_export_or_sync() {
    let root = scratch("local-only-isolation");
    let mut fixture = windows_machine();
    let rule = shellune_core::CustomHighlightRule::new(
        "OOM",
        "Out of memory",
        false,
        shellune_core::HighlightColorSlot::Red,
        shellune_core::HighlightScope::Global,
    )
    .expect("rule");
    fixture.state.preferences.monitor_enabled = Some(false);
    fixture.state.preferences.monitor_resources_enabled = Some(false);
    fixture.state.preferences.monitor_processes_enabled = Some(true);
    fixture.state.preferences.monitor_containers_enabled = Some(false);
    fixture.state.preferences.monitor_interval_secs = Some(12);
    fixture.state.preferences.command_history_enabled = Some(false);
    fixture.state.preferences.inline_history_suggestions_enabled = Some(false);
    fixture.state.preferences.path_completion_enabled = Some(false);
    fixture.state.preferences.history_suggest_min_len = Some(4);
    fixture.state.preferences.history_suggest_max_len = Some(128);
    fixture.state.preferences.custom_highlight_rules = Some(vec![rule.clone()]);
    save_state(&root, &fixture.state);

    let history_store = shellune_storage::CommandHistoryStore::at(&root);
    let mut history = shellune_storage::CommandHistoryBook::new();
    history.record(shellune_storage::CommandHistoryEntry::new(
        "cat /etc/local-only-command-marker",
        Some(fixture.password_host),
        Some("web".to_owned()),
        shellune_storage::CommandHistorySource::Manual,
        1_800_000_000,
    ));
    history_store.save(&history).expect("saves command history");
    let history_before = std::fs::read(history_store.path()).expect("reads history bytes");

    let local_data = LocalData::at(&root);
    let loaded = local_data.load().expect("loads local data");
    let exported =
        ShelluneData::export_from_vault(&loaded, &options(Platform::Windows), None, None)
            .expect("exports")
            .document;
    let exported_text = String::from_utf8(exported.to_json().expect("encodes")).expect("utf-8");

    for forbidden in [
        "local-only-command-marker",
        "command_history",
        "command-history",
        "monitor_enabled",
        "monitor_resources_enabled",
        "monitor_processes_enabled",
        "monitor_containers_enabled",
        "monitor_interval_secs",
        "command_history_enabled",
        "inline_history_suggestions_enabled",
        "path_completion_enabled",
        "history_suggest_min_len",
        "history_suggest_max_len",
        "custom_highlight_rules",
    ] {
        assert!(
            !exported_text.contains(forbidden),
            "{forbidden} must never enter portable export: {exported_text}"
        );
    }

    // Applying a remote document with Replace mode keeps command-history.json and
    // device-local monitor/history/highlight preferences completely intact.
    let mut remote_fixture = windows_machine();
    remote_fixture.state.preferences.theme = Some("light".to_owned());
    let remote_doc = ShelluneData::export_from_vault(
        &remote_fixture.state,
        &options(Platform::Windows),
        None,
        None,
    )
    .expect("exports remote")
    .document;
    remote_doc
        .plan(&loaded, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned")
        .apply(&local_data, "sync")
        .expect("applied");

    let after = local_data.load().expect("loads after apply");
    assert_eq!(after.preferences.theme.as_deref(), Some("light"));
    assert_eq!(after.preferences.monitor_enabled, Some(false));
    assert_eq!(after.preferences.monitor_resources_enabled, Some(false));
    assert_eq!(after.preferences.monitor_processes_enabled, Some(true));
    assert_eq!(after.preferences.monitor_containers_enabled, Some(false));
    assert_eq!(after.preferences.monitor_interval_secs, Some(12));
    assert_eq!(after.preferences.command_history_enabled, Some(false));
    assert_eq!(
        after.preferences.inline_history_suggestions_enabled,
        Some(false)
    );
    assert_eq!(after.preferences.path_completion_enabled, Some(false));
    assert_eq!(after.preferences.history_suggest_min_len, Some(4));
    assert_eq!(after.preferences.history_suggest_max_len, Some(128));
    assert_eq!(after.preferences.custom_highlight_rules(), &[rule]);
    assert_eq!(
        std::fs::read(history_store.path()).expect("history still intact"),
        history_before
    );
    assert_eq!(history_store.load().expect("loads history"), history);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn workbench_density_and_padding_travel_per_platform_while_drawer_pill_and_mcp_clients_stay_local()
{
    let root_a = scratch("workbench-platform-a");
    let root_b = scratch("workbench-platform-b");

    let mut fixture = windows_machine();
    fixture.state.preferences.ui_density = Some("compact".to_owned());
    fixture.state.preferences.terminal_padding = Some("relaxed".to_owned());
    fixture.state.preferences.workbench_left_mode = Some("hidden".to_owned());
    fixture.state.preferences.bottom_drawer_open = Some(true);
    fixture.state.preferences.bottom_drawer_height = Some(290.0);
    fixture.state.preferences.bottom_drawer_tab = Some("history".to_owned());
    fixture.state.preferences.monitor_status_pill = Some(false);
    save_state(&root_a, &fixture.state);

    // Device-local external MCP client definitions on machine A.
    let mcp_store_a = shellune_storage::ExternalMcpClientStore::at(&root_a);
    let mut mcp_book = shellune_storage::ExternalMcpClientBook::new();
    let mut server = shellune_storage::ExternalMcpServerConfig::new(
        "Local Dev MCP",
        shellune_storage::ExternalMcpTransport::Stdio {
            command: "/usr/local/bin/local-mcp-marker".to_owned(),
            args: vec!["--stdio".to_owned()],
            cwd: None,
            env_keys: vec!["API_TOKEN".to_owned()],
        },
    );
    server.enabled = true;
    mcp_book.upsert(server).expect("valid server");
    mcp_store_a.save(&mcp_book).expect("saves mcp_clients.json");
    let mcp_before = std::fs::read(mcp_store_a.path()).expect("reads mcp_clients.json");

    let data_a = LocalData::at(&root_a);
    let loaded_a = data_a.load().expect("loads machine A");
    let exported =
        ShelluneData::export_from_vault(&loaded_a, &options(Platform::Windows), None, None)
            .expect("exports")
            .document;
    let exported_text = String::from_utf8(exported.to_json().expect("encodes")).expect("utf-8");

    // PlatformData carries ui_density and terminal_padding (not SharedPreferences).
    let win_platform = exported
        .platform(Platform::Windows)
        .expect("windows platform section");
    assert_eq!(win_platform.ui_density.as_deref(), Some("compact"));
    assert_eq!(win_platform.terminal_padding.as_deref(), Some("relaxed"));
    let shared_prefs_json =
        serde_json::to_string(exported.shared().preferences()).expect("encodes shared prefs");
    assert!(!shared_prefs_json.contains("ui_density"));
    assert!(!shared_prefs_json.contains("terminal_padding"));

    // Device-local layout, pill, and mcp_clients.json never enter portable export.
    for forbidden in [
        "workbench_left_mode",
        "bottom_drawer_open",
        "bottom_drawer_height",
        "bottom_drawer_tab",
        "monitor_status_pill",
        "local-mcp-marker",
        "mcp_clients",
    ] {
        assert!(
            !exported_text.contains(forbidden),
            "{forbidden} leaked into portable export: {exported_text}"
        );
    }

    // Applying onto Windows machine B transfers ui_density and terminal_padding via PlatformData,
    // while preserving machine B's own device-local drawer/workbench/pill choices.
    let mut local_b_state = LocalState::default();
    local_b_state.preferences.workbench_left_mode = Some("rail".to_owned());
    local_b_state.preferences.bottom_drawer_open = Some(false);
    local_b_state.preferences.bottom_drawer_height = Some(180.0);
    local_b_state.preferences.bottom_drawer_tab = Some("blocks".to_owned());
    local_b_state.preferences.monitor_status_pill = Some(true);
    save_state(&root_b, &local_b_state);

    let data_b = LocalData::at(&root_b);
    let loaded_b = data_b.load().expect("loads B");
    exported
        .plan(&loaded_b, Platform::Windows, ApplyMode::Replace, None)
        .expect("planned")
        .apply(&data_b, "sync")
        .expect("applied");

    let after_b = data_b.load().expect("loads B after apply");
    assert_eq!(after_b.preferences.ui_density.as_deref(), Some("compact"));
    assert_eq!(
        after_b.preferences.terminal_padding.as_deref(),
        Some("relaxed")
    );
    assert_eq!(
        after_b.preferences.workbench_left_mode.as_deref(),
        Some("rail")
    );
    assert_eq!(after_b.preferences.bottom_drawer_open, Some(false));
    assert_eq!(after_b.preferences.bottom_drawer_height, Some(180.0));
    assert_eq!(
        after_b.preferences.bottom_drawer_tab.as_deref(),
        Some("blocks")
    );
    assert_eq!(after_b.preferences.monitor_status_pill, Some(true));

    // Applying onto a Linux machine (no Linux section in document) leaves Linux's ui_density/terminal_padding untouched.
    let root_linux = scratch("workbench-platform-linux");
    let data_linux = LocalData::at(&root_linux);
    let mut local_linux = LocalState::default();
    local_linux.preferences.ui_density = Some("comfortable".to_owned());
    local_linux.preferences.terminal_padding = Some("compact".to_owned());
    save_state(&root_linux, &local_linux);
    let loaded_linux = data_linux.load().expect("loads linux");
    let linux_outcome = exported
        .plan(&loaded_linux, Platform::Linux, ApplyMode::Replace, None)
        .expect("linux plan")
        .apply(&data_linux, "sync")
        .expect("linux applied");
    assert_eq!(
        linux_outcome.state.preferences.ui_density.as_deref(),
        Some("comfortable")
    );
    assert_eq!(
        linux_outcome.state.preferences.terminal_padding.as_deref(),
        Some("compact")
    );
    let _ = std::fs::remove_dir_all(root_linux);

    // Re-applying remote onto machine A leaves mcp_clients.json byte-identical.
    assert_eq!(
        std::fs::read(mcp_store_a.path()).expect("reads mcp_clients.json"),
        mcp_before
    );

    let _ = std::fs::remove_dir_all(root_a);
    let _ = std::fs::remove_dir_all(root_b);
}
