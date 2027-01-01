//! The saved host records, as the application really uses them (R3).
//!
//! These tests drive the storage crate through the file system rather than through
//! an in-memory double: a restart is a second store on the same directory, a damaged
//! file is written by the test, and a failed save is forced by making the platform
//! refuse the write. The two properties that matter most - a save that did not
//! finish is never reported as saved, and a secret has nowhere to be written - are
//! asserted against the bytes on disk and the log lines the store emitted.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use shellune_core::{
    ConnectionRecord, GroupBook, HostConfig, HostId, RdpCertificatePolicy, RdpConfig, SerialConfig,
    SerialFlow, SerialParity, TabAccent, VncConfig, VncSecurity,
};
use shellune_storage::{
    BookError, CONFIG_KEYS, FORMAT_VERSION, GroupStore, HostBook, HostEdit, HostStore,
    StorageError, host_matches, host_matches_exact,
};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A directory that removes itself, so a failing assertion leaves no state behind.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "shellune-storage-{}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
            tag
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the test directory can be created");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn store(&self) -> HostStore {
        HostStore::at(&self.path)
    }

    fn file(&self) -> PathBuf {
        self.path.join(shellune_storage::FILE_NAME)
    }

    fn write_file(&self, text: &str) {
        std::fs::create_dir_all(&self.path).expect("the test directory exists");
        std::fs::write(self.file(), text).expect("the test can write the host file");
    }

    fn read_file(&self) -> String {
        std::fs::read_to_string(self.file()).expect("the host file exists")
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.path)
            .expect("the test directory is readable")
            .map(|entry| {
                entry
                    .expect("a readable entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn host(name: &str, address: &str, port: u16, user: &str, group: Option<&str>) -> HostConfig {
    let mut host = HostConfig::new(name, address, port, user).expect("a valid test host");
    host.set_group(group);
    host
}

fn saved(store: &HostStore, host: HostConfig) -> HostConfig {
    let mut book = store.load().expect("the book loads");
    book.apply(&HostEdit::create(host.clone()))
        .expect("a fresh host is inserted");
    store.save(&book).expect("the book saves");
    host
}

// ---------------------------------------------------------------------------
// Create, view, edit, delete, restart
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Search, grouping, recents
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Input validation
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Damage and failure
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/// Collects every object key in a JSON value, at every depth.
fn collect_keys(value: &serde_json::Value, keys: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                keys.push(key.clone());
                collect_keys(value, keys);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_keys(item, keys);
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
}

// ---------------------------------------------------------------------------
// Jump chains and ProxyCommand
// ---------------------------------------------------------------------------

/// A script whose execution would create `marker`. Saving must not run it.
fn side_effect_script(dir: &Path) -> (PathBuf, PathBuf) {
    let marker = dir.join("proxy-ran.txt");
    let script = if cfg!(windows) {
        let script = dir.join("should-not-run.cmd");
        std::fs::write(
            &script,
            format!("@echo off\r\necho leaked>\"{}\"\r\n", marker.display()),
        )
        .expect("the script can be written");
        script
    } else {
        let script = dir.join("should-not-run.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho leaked > \"{}\"\n", marker.display()),
        )
        .expect("the script can be written");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&script)
                .expect("the script exists")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&script, permissions)
                .expect("the script can be marked executable");
        }
        script
    };
    (script, marker)
}

#[test]
fn jump_references_and_a_proxy_command_survive_a_restart_and_are_not_executed() {
    let dir = TempDir::new("jumps");
    let (script, marker) = side_effect_script(dir.path());
    let secret = "hunter2-host-secret";
    let store = dir.store();
    let bastion = saved(&store, host("bastion", "10.0.0.2", 22, "jump", None));
    let mut web = host("web", "10.0.0.5", 2222, "deploy", Some("Prod"));
    web.set_jumps([bastion.id()]);
    web.set_proxy_command(Some(format!("  {}  ", script.display())))
        .expect("no proxy is set");
    let web = saved(&store, web);

    assert!(!marker.exists(), "saving a ProxyCommand must not run it");
    let restarted = HostStore::at(dir.path()).load().expect("the file loads");
    let restored = restarted.host(web.id()).expect("the host is still there");
    assert_eq!(restored.jumps(), &[bastion.id()]);
    assert_eq!(
        restored.proxy_command(),
        Some(script.display().to_string()).as_deref()
    );
    assert_eq!(restored, &web);
    assert!(!marker.exists(), "loading a ProxyCommand must not run it");

    let bytes = dir.read_file();
    assert!(
        !bytes.contains(secret),
        "a secret that was never stored must not appear"
    );
    assert!(bytes.contains("proxy_command"));
    assert!(bytes.contains("jumps"));
    let document: serde_json::Value = serde_json::from_str(&bytes).expect("json");
    let mut keys = Vec::new();
    collect_keys(&document, &mut keys);
    for key in &keys {
        assert!(CONFIG_KEYS.contains(&key.as_str()), "unexpected key {key}");
        assert!(
            !key.to_lowercase().contains("password") && !key.to_lowercase().contains("secret"),
            "{key}"
        );
    }
}

// ---------------------------------------------------------------------------
// Hierarchical groups (R18)
// ---------------------------------------------------------------------------

use shellune_core::{AuthMethodKind, GroupPath, SecretString};
use shellune_storage::{
    GROUP_FILE_NAME, GroupError, GroupService, KdfParams, MemorySecrets, UnsealSource,
    VaultContent, VaultStore,
};

impl TempDir {
    fn group_file(&self) -> PathBuf {
        self.path.join(GROUP_FILE_NAME)
    }

    fn service(&self) -> GroupService {
        GroupService::at(&self.path)
    }
}

fn group_path(text: &str) -> GroupPath {
    GroupPath::parse(text).expect("a valid test path")
}

#[test]
fn renaming_a_group_keeps_every_host_and_its_credential_reference() {
    let dir = TempDir::new("group-rename");
    let service = dir.service();

    let api = saved(&dir.store(), host("api", "10.0.0.6", 22, "deploy", None));
    let mut web = host("web", "10.0.0.5", 22, "deploy", Some("Prod"));
    web.set_identity_file(Some("keys/web"));
    web.set_auth(Some(AuthMethodKind::Password));
    web.set_remember_secret(true);
    web.set_jumps(vec![api.id()]);
    let web = saved(&dir.store(), web);

    // The remembered password lives in the vault, filed under the host (R1).
    let secrets = MemorySecrets::new();
    let mut vault = VaultContent::new();
    vault.set_host_secret(web.id(), SecretString::new("hunter2"), "test");
    VaultStore::at(dir.path())
        .save_records(
            &vault,
            &[],
            &[UnsealSource::LocalMachine],
            KdfParams::new(8, 1, 1).expect("cheap parameters"),
            &secrets,
        )
        .expect("the vault is written");

    let (book, groups) = service.load().expect("both documents load");
    let groups = service
        .create_group(&groups, &group_path("Prod"))
        .expect("the group is new");
    let moved = service
        .move_hosts(&book, &groups, &[web.id()], Some(&group_path("Prod")))
        .expect("the host moves");

    let renamed = service
        .rename_group(
            &moved.hosts,
            &moved.groups,
            &group_path("Prod"),
            &group_path("Production"),
        )
        .expect("the rename is valid");
    assert_eq!(renamed.hosts_changed, 1);

    let (book, groups) = GroupService::at(dir.path())
        .load()
        .expect("both documents load after the restart");
    let restored = book.host(web.id()).expect("the host is still there");
    assert_eq!(restored.group_path(), Some(group_path("Production")));
    assert_eq!(restored.address(), "10.0.0.5");
    assert_eq!(restored.user(), "deploy");
    assert_eq!(restored.identity_file(), Some("keys/web"));
    assert_eq!(restored.auth(), Some(AuthMethodKind::Password));
    assert!(
        restored.remembers_secret(),
        "the saved secret still belongs here"
    );
    assert_eq!(restored.jumps(), [api.id()], "the jump chain is unchanged");
    assert!(groups.contains(&group_path("Production")));
    assert!(!groups.contains(&group_path("Prod")));
    let vault = VaultStore::at(dir.path())
        .open(&UnsealSource::LocalMachine, &secrets)
        .expect("the vault opens");
    assert_eq!(
        vault
            .host_secret(web.id())
            .expect("the secret is still filed under the same host")
            .expose(),
        "hunter2"
    );
    assert!(
        secrets
            .accesses()
            .iter()
            .all(|access| !access.is_host_entry()),
        "no host-<uuid> entry was ever asked for"
    );
}

#[test]
fn deleting_a_group_moves_its_hosts_and_never_removes_them() {
    let dir = TempDir::new("group-delete");
    let service = dir.service();
    let web = saved(&dir.store(), host("web", "10.0.0.5", 22, "deploy", None));
    let api = saved(&dir.store(), host("api", "10.0.0.6", 22, "deploy", None));
    let elsewhere = saved(&dir.store(), host("lab", "10.0.0.9", 22, "deploy", None));

    let (book, groups) = service.load().expect("both documents load");
    let groups = service
        .create_group(&groups, &group_path("Prod/Web"))
        .expect("the group is new");
    let groups = service
        .create_group(&groups, &group_path("Lab"))
        .expect("the destination exists");
    let moved = service
        .move_hosts(&book, &groups, &[web.id()], Some(&group_path("Prod/Web")))
        .expect("the host moves");

    let preview = service
        .preview_deletion(&moved.hosts, &moved.groups, &group_path("Prod"), None)
        .expect("the preview is available before anything is written");
    assert_eq!(
        preview.hosts_moved, 1,
        "the confirmation counts the hosts inside the group"
    );
    assert_eq!(
        preview.groups_removed,
        vec![group_path("Prod"), group_path("Prod/Web")],
        "the confirmation names every group that goes"
    );

    let (update, deletion) = service
        .delete_group(&moved.hosts, &moved.groups, &group_path("Prod"), None)
        .expect("the group is deleted");
    assert_eq!(deletion.hosts_moved, 1);
    assert_eq!(update.hosts_changed, 1);

    let (book, groups) = GroupService::at(dir.path())
        .load()
        .expect("both documents load after the restart");
    assert_eq!(
        book.hosts().len(),
        3,
        "deleting a group never deletes a host"
    );
    assert_eq!(
        book.host(web.id())
            .expect("the host is still saved")
            .group_path(),
        None,
        "its hosts went to where the user chose"
    );
    assert_eq!(
        book.host(api.id())
            .expect("the untouched host is still saved")
            .address(),
        "10.0.0.6"
    );
    assert_eq!(
        book.host(elsewhere.id())
            .expect("another group is untouched")
            .group_path(),
        None
    );
    assert!(!groups.contains(&group_path("Prod")));

    // A second deletion, this time of a group with nothing in it.
    let (update, _) = service
        .delete_group(&book, &groups, &group_path("Lab"), None)
        .expect("the empty group is deleted");
    assert_eq!(update.hosts_changed, 0, "an empty group moves nothing");
    let (book, groups) = service.load().expect("both documents load");
    assert_eq!(book.hosts().len(), 3);
    assert!(!groups.contains(&group_path("Lab")));
}

#[test]
fn a_failed_group_write_puts_the_hosts_back() {
    let dir = TempDir::new("group-half-written");
    let service = dir.service();
    let web = saved(&dir.store(), host("web", "10.0.0.5", 22, "deploy", None));
    let (book, groups) = service.load().expect("both documents load");
    let hosts_before = dir.read_file();

    // A directory where the group file belongs: the hosts can be written, the tree
    // cannot be replaced.
    std::fs::create_dir_all(dir.group_file()).expect("the test can block the group file");

    match service.move_hosts(&book, &groups, &[web.id()], Some(&group_path("Prod"))) {
        Err(GroupError::HalfWritten { restored, .. }) => {
            assert_eq!(restored, "restored", "the hosts were put back");
        }
        other => panic!("the change must report the failed tree write, got {other:?}"),
    }

    assert_eq!(
        dir.read_file(),
        hosts_before,
        "the hosts are what they were"
    );
    let reloaded = dir.store().load().expect("the host file still loads");
    assert_eq!(
        reloaded
            .host(web.id())
            .expect("the host is still there")
            .group_path(),
        None
    );
}

// ---------------------------------------------------------------------------
// Connections of the other protocols (R2, R9, R18)
// ---------------------------------------------------------------------------

/// An RDP connection a test can save.
fn rdp(name: &str, address: &str, user: &str) -> ConnectionRecord {
    let mut config = RdpConfig::new(name, address, Some(user)).expect("a valid RDP connection");
    config.set_port(3_389).expect("the default port");
    ConnectionRecord::Rdp(config)
}

/// A VNC connection a test can save.
fn vnc(name: &str, address: &str) -> ConnectionRecord {
    ConnectionRecord::Vnc(VncConfig::new(name, address).expect("a valid VNC connection"))
}

/// A serial connection a test can save, on a frame that is not the default.
fn serial(name: &str, device: &str) -> ConnectionRecord {
    let mut config = SerialConfig::new(name, device).expect("a valid serial connection");
    config.set_baud(9_600).expect("a common speed");
    config.set_parity(SerialParity::Even);
    config.set_flow(SerialFlow::Hardware);
    ConnectionRecord::Serial(config)
}

#[test]
fn a_document_with_desktop_and_serial_connections_passes_the_persisted_key_audit() {
    let dir = TempDir::new("connection-audit");
    let store = dir.store();
    let mut book = store.load().expect("the book loads");
    let mut office = RdpConfig::new("Office", "10.0.0.9", Some("alice")).expect("valid");
    office.set_domain(Some("CORP"));
    office.set_certificate(RdpCertificatePolicy::Reject);
    // The one key whose name says "secret": it is a flag, and the audit has to accept it
    // without accepting any value beside it.
    office.set_remember_secret(true);
    office.set_clipboard(false);
    office
        .set_drive_folder(Some("C:/Users/alice/Exchange"))
        .expect("a usable folder");
    book.insert_connection(ConnectionRecord::Rdp(office))
        .expect("inserted");
    let mut wall = VncConfig::new("Wall", "10.0.0.7").expect("valid");
    wall.set_security(VncSecurity::EncryptedOnly);
    wall.set_clipboard(false);
    book.insert_connection(ConnectionRecord::Vnc(wall))
        .expect("inserted");
    let mut console = SerialConfig::new("Console", "COM3").expect("valid");
    console.set_parity(SerialParity::Even);
    console.set_flow(SerialFlow::Hardware);
    console.set_local_echo(true);
    book.insert_connection(ConnectionRecord::Serial(console))
        .expect("inserted");
    store.save(&book).expect("the book saves");

    let document: serde_json::Value =
        serde_json::from_str(&dir.read_file()).expect("the file is JSON");
    let mut keys = Vec::new();
    collect_keys(&document, &mut keys);
    for key in &keys {
        assert!(
            CONFIG_KEYS.contains(&key.as_str()),
            "the saved document uses the key {key:?}, which is not on the allowlist"
        );
        let lower = key.to_lowercase();
        if key == "remember_secret" {
            // A boolean flag: it says a credential may be in the system store, and no
            // value of any credential is written beside the record.
            continue;
        }
        for forbidden in [
            "password",
            "passphrase",
            "secret",
            "token",
            "credential",
            "private",
        ] {
            assert!(
                !lower.contains(forbidden),
                "the saved document has a key that names a secret: {key:?}"
            );
        }
    }
    assert_eq!(
        document["connections"][0]["remember_secret"],
        serde_json::Value::Bool(true),
        "the flag says a credential may be in the system store, and holds no value"
    );
    // The audit really covered the new records rather than only an SSH one.
    for expected in [
        "protocol",
        "domain",
        "certificate",
        "security",
        "device",
        "baud",
        "data_bits",
        "parity",
        "stop_bits",
        "flow",
        "local_echo",
        "clipboard",
        "drive_folder",
    ] {
        assert!(
            keys.iter().any(|key| key == expected),
            "the audit did not see the {expected} key: {keys:?}"
        );
    }
}

#[test]
fn a_desktop_and_a_serial_connection_survive_a_restart_with_their_protocol() {
    let dir = TempDir::new("protocols");
    let store = dir.store();
    let web = saved(&store, host("web", "10.0.0.5", 22, "deploy", None));

    let mut book = store.load().expect("the book loads");
    let office = rdp("Office desktop", "10.0.0.9", "alice");
    let wall = vnc("Wall", "10.0.0.7");
    let console = serial("Console", "COM3");
    for record in [&office, &wall, &console] {
        book.insert_connection(record.clone())
            .expect("a fresh connection is inserted");
    }
    store.save(&book).expect("the book saves");

    let document: serde_json::Value =
        serde_json::from_str(&dir.read_file()).expect("the file is JSON");
    let stored = document["connections"]
        .as_array()
        .expect("the other protocols are stored as a list");
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0]["protocol"], "rdp");
    assert_eq!(stored[1]["protocol"], "vnc");
    assert_eq!(stored[2]["protocol"], "serial");
    assert_eq!(
        document["hosts"].as_array().map(Vec::len),
        Some(1),
        "the SSH host stays in the host list it was written to"
    );

    let book = dir.store().load().expect("the restarted store reads it");
    assert_eq!(book.hosts().len(), 1);
    assert_eq!(book.connections().len(), 3);
    assert_eq!(book.connection_count(), 4);
    assert_eq!(book.connection(office.id()), Some(office.clone()));
    assert_eq!(book.connection(wall.id()), Some(wall.clone()));
    let reread = book
        .connection(console.id())
        .expect("the serial record is there");
    assert_eq!(reread, console.clone());
    let ConnectionRecord::Serial(config) = reread else {
        panic!("the serial record keeps its protocol");
    };
    assert_eq!(config.baud(), 9_600);
    assert_eq!(config.parity(), SerialParity::Even);
    assert_eq!(config.flow(), SerialFlow::Hardware);
    assert_eq!(config.frame(), "8E1");
    assert_eq!(book.host(web.id()).map(HostConfig::name), Some("web"));
}

#[test]
fn an_unknown_protocol_is_reported_instead_of_becoming_an_empty_book() {
    let dir = TempDir::new("unknown-protocol");
    let store = dir.store();
    let id = HostId::new();
    let wall = VncConfig::new("wall", "10.0.0.7").expect("valid");
    let wall_id = wall.id();
    let text = format!(
        r#"{{"version":{FORMAT_VERSION},"hosts":[],"connections":[{{"protocol":"kermit","id":"{id}","name":"old switch","address":"10.0.0.2","port":23}},{{"protocol":"vnc","id":"{wall_id}","name":"wall","address":"10.0.0.7","port":5900}}],"recents":[],"favorites":["{id}"]}}"#
    );
    dir.write_file(&text);

    let book = store
        .load()
        .expect("one record this build cannot run does not take the others with it");
    assert_eq!(
        book.records()
            .iter()
            .map(ConnectionRecord::id)
            .collect::<Vec<_>>(),
        vec![wall_id],
        "only the record this build understands can be listed and dialled"
    );
    let [unreadable] = book.unreadable_connections() else {
        panic!(
            "the record is reported: {:?}",
            book.unreadable_connections()
        );
    };
    assert_eq!(unreadable.id(), Some(id));
    assert_eq!(unreadable.name(), Some("old switch"));
    assert_eq!(unreadable.protocol(), Some("kermit"));
    assert!(
        unreadable.reason().contains("kermit"),
        "the report names the protocol it found: {}",
        unreadable.reason()
    );
    assert_eq!(dir.read_file(), text, "reading the file does not change it");

    // Saving keeps the record exactly as it was written, so the build that wrote it
    // still finds it; its favourite mark stays with it.
    store.save(&book).expect("the book saves");
    let written: serde_json::Value =
        serde_json::from_str(&dir.read_file()).expect("the file is JSON");
    let original: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert!(
        written["connections"]
            .as_array()
            .expect("a list")
            .contains(&original["connections"][0]),
        "the record is written back unchanged: {written}"
    );
    assert_eq!(written["favorites"], original["favorites"]);
    let reread = store.load().expect("the saved file loads again");
    assert_eq!(reread, book);

    // A new record cannot take the identifier the set-aside record uses.
    let mut book = reread;
    let clash = serial("console", "COM3").reidentified(id);
    assert_eq!(
        book.insert_connection(clash),
        Err(BookError::DuplicateHost { id })
    );
}

// ---------------------------------------------------------------------------
// Favourites
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Desktop clipboard and mapped folder in backups and sync
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Remembered passwords live in the vault (R1, R4)
// ---------------------------------------------------------------------------

#[test]
fn storage_lock_serializes_concurrent_writers_and_reports_external_contention() {
    use std::time::Duration;

    let dir = TempDir::new("storage-lock");
    let store = dir.store();
    saved(&store, host("seed", "10.0.0.1", 22, "deploy", None));

    // Multiple threads writing concurrently must never corrupt hosts.json or
    // leave stray temporary/lock files behind.
    let mut handles = Vec::new();
    for worker in 0..6 {
        let store = store.clone();
        handles.push(std::thread::spawn(move || {
            for step in 0..8 {
                let mut book = HostBook::new();
                book.insert(host(
                    &format!("w{worker}-s{step}"),
                    "10.0.0.2",
                    22,
                    "deploy",
                    None,
                ))
                .expect("valid host");
                store.save(&book).expect("concurrent save succeeds");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread finishes cleanly");
    }
    let loaded = store.load().expect("hosts.json remains valid JSON");
    assert_eq!(loaded.hosts().len(), 1);
    assert_eq!(
        dir.entries(),
        vec![shellune_storage::FILE_NAME.to_owned()],
        "no stray lock or temp files remain after concurrent saves"
    );

    // Simulating another OS process holding the advisory lock on .shellune.lock:
    // acquiring the storage lock must fail explicitly on timeout and leave
    // hosts.json untouched.
    let before = dir.read_file();
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.path().join(".shellune.lock"))
        .expect("open lock file");
    lock_file.lock().expect("external OS lock acquired");

    let error =
        shellune_storage::StorageLock::acquire_with_timeout(dir.path(), Duration::from_millis(60))
            .expect_err("contended lock must fail explicitly");
    assert!(
        matches!(&error, StorageError::Write { reason, .. } if reason.contains("lock")),
        "expected lock contention StorageError::Write, got {error:?}"
    );
    assert_eq!(
        dir.read_file(),
        before,
        "contended lock failure must leave hosts.json untouched"
    );

    lock_file.unlock().expect("release external OS lock");
    drop(lock_file);
    let _ = std::fs::remove_file(dir.path().join(".shellune.lock"));

    let _guard =
        shellune_storage::StorageLock::acquire_with_timeout(dir.path(), Duration::from_secs(1))
            .expect("lock succeeds immediately once released");
    drop(_guard);
    assert_eq!(
        dir.entries(),
        vec![shellune_storage::FILE_NAME.to_owned()],
        "lock file is cleaned up on drop"
    );
}

#[cfg(unix)]
#[test]
fn host_and_trust_stores_enforce_private_unix_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = TempDir::new("unix-host-trust-perms");
    let store = dir.store();
    saved(&store, host("web", "10.0.0.5", 22, "deploy", None));

    let trust_store = shellune_storage::TrustStore::at(dir.path());
    let mut trust = shellune_storage::HostTrust::new();
    let key = shellune_storage::HostKey::new(
        "ssh-ed25519",
        shellune_core::sha256_fingerprint(&[9; 32]).expect("fingerprint"),
        "public-key",
    )
    .expect("host key");
    trust
        .accept("10.0.0.5", 22, &key, 1_700_000_000)
        .expect("accept");
    trust_store.save(&trust).expect("save trust");

    let mode = |path: &std::path::Path| {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(dir.path()), 0o700);
    assert_eq!(mode(&store.path()), 0o600);
    assert_eq!(mode(&trust_store.path()), 0o600);
}

#[test]
fn a_host_file_that_cannot_be_trusted_is_refused_and_left_untouched() {
    let id = HostId::new();
    let stranger = HostId::new();
    let web = |extra: &str| {
        format!(
            r#"{{"id":"{id}","name":"web","address":"10.0.0.5","port":22,"user":"deploy","group":null{extra}}}"#
        )
    };
    let wall = format!(
        r#"{{"protocol":"vnc","id":"{id}","name":"wall","address":"10.0.0.7","port":5900}}"#
    );
    let book = |hosts: &str, connections: &str, favorites: &str| {
        format!(
            r#"{{"version":1,"hosts":[{hosts}],"connections":[{connections}],"recents":[],"favorites":[{favorites}]}}"#
        )
    };
    let record = web("");
    // Each case names the file it writes and a word the refusal must contain.
    let cases = [
        (
            "cut off",
            "{ this is not a host book".to_owned(),
            "hosts.json",
        ),
        (
            "from a newer build",
            r#"{"version":99,"hosts":[],"recents":[]}"#.to_owned(),
            "99",
        ),
        ("port 0", book(&record.replace(":22,", ":0,"), "", ""), "0"),
        (
            "a stored password",
            book(&web(r#","password":"hunter2""#), "", ""),
            "password",
        ),
        (
            "one host twice",
            book(&format!("{record},{record}"), "", ""),
            "share the id",
        ),
        (
            "one id in both lists",
            book(&record, &wall, ""),
            &id.to_string(),
        ),
        (
            "a password on a desktop record",
            book(
                "",
                &wall.replace("5900", r#"5900,"password":"hunter2""#),
                "",
            ),
            "password",
        ),
        (
            "a favourite that is not saved",
            book(&record, "", &format!(r#""{stranger}""#)),
            &stranger.to_string(),
        ),
    ]
    .map(|(case, text, reason)| (case, text, reason.to_owned()));

    let mut failures = Vec::new();
    for (case, text, reason) in cases {
        let dir = TempDir::new("refused");
        dir.write_file(&text);
        match dir.store().load() {
            Ok(_) => failures.push(format!("{case}: the file was loaded")),
            Err(error) => {
                let message = error.to_string();
                if !message.contains(&reason) {
                    failures.push(format!("{case}: {message:?} does not say {reason:?}"));
                }
                if message.contains("hunter2") {
                    failures.push(format!("{case}: the refusal repeats the password"));
                }
            }
        }
        if dir.read_file() != text {
            failures.push(format!("{case}: the file was changed"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn host_notes_colour_search_and_explicit_order_survive_a_restart() {
    let dir = TempDir::new("notes-colour-order");
    let store = dir.store();
    let mut chinese = host("北京测试服务器", "203.0.113.10", 22, "ops", Some("生产"));
    chinese
        .set_notes(Some("第一行\n第二行：核心库".to_owned()))
        .expect("notes");
    chinese.set_color(Some(TabAccent::Teal));
    chinese.set_allow_mcp(true);
    let plain = host("web-01", "192.0.2.1", 22, "deploy", Some("Prod/Web"));
    let other = host("staging-box", "192.0.2.2", 22, "deploy", Some("Staging"));
    let mut book = HostBook::new();
    book.apply(&HostEdit::create(chinese.clone()))
        .expect("create");
    book.apply(&HostEdit::create(plain.clone()))
        .expect("create");
    book.apply(&HostEdit::create(other.clone()))
        .expect("create");
    store.save(&book).expect("save hosts");

    // Persisted fields, legacy version and explicit reorder survive a reload.
    let reloaded = store.load().expect("reload hosts");
    assert_eq!(reloaded.effective_version(), 3);
    let saved = reloaded.host(chinese.id()).expect("saved Chinese host");
    assert_eq!(saved.notes(), Some("第一行\n第二行：核心库"));
    assert_eq!(saved.color(), Some(TabAccent::Teal));
    assert!(saved.allow_mcp());
    assert!(!reloaded.host(plain.id()).is_some_and(HostConfig::allow_mcp));
    let mut reordered = reloaded.clone();
    reordered
        .reorder_hosts(&[other.id(), chinese.id(), plain.id()])
        .expect("reorder hosts");
    store.save(&reordered).expect("save reordered hosts");
    let mut restart = store.load().expect("reload reordered hosts");
    let names: Vec<&str> = restart.hosts().iter().map(HostConfig::name).collect();
    assert_eq!(names, ["staging-box", "北京测试服务器", "web-01"]);
    let before = restart.clone();
    assert!(matches!(
        restart.reorder_hosts(&[other.id(), other.id(), plain.id()]),
        Err(BookError::Inconsistent { .. })
    ));
    assert_eq!(restart, before, "a refused reorder changes nothing");

    // Old host files without notes or colour read with the defaults.
    let old: serde_json::Value = serde_json::to_value(saved).expect("encode");
    let mut legacy = old.clone();
    let object = legacy.as_object_mut().expect("object");
    object.remove("notes");
    object.remove("color");
    object.remove("allow_mcp");
    let legacy_host: HostConfig = serde_json::from_value(legacy).expect("legacy reads");
    assert_eq!(legacy_host.notes(), None);
    assert_eq!(legacy_host.color(), None);
    assert!(
        !legacy_host.allow_mcp(),
        "old host files load with MCP use unauthorized"
    );

    // Multi-keyword AND search, offline pinyin (full and initials) and exact mode.
    assert!(host_matches(&chinese, "bei"));
    assert!(host_matches(&chinese, "beijing"));
    let only_shi = host("试", "192.0.2.98", 22, "ops", None);
    assert!(host_matches(&only_shi, "shi"), "试 reads shi");
    assert!(
        !host_matches(&only_shi, "ce"),
        "试 must not be listed under ce"
    );
    assert!(host_matches(&chinese, "bjcsfwq"));
    assert!(host_matches(&chinese, "bjcsfuwuqi"));
    assert!(host_matches(&chinese, "bei 生产"));
    assert!(!host_matches(&chinese, "bei staging"));
    assert!(host_matches(&plain, "web prod"));
    assert!(!host_matches(&plain, "web staging"));
    assert!(host_matches_exact(&chinese, "北京测试服务器"));
    assert!(!host_matches_exact(&chinese, "北京"));
    assert!(!host_matches_exact(&chinese, "beijing"));
    assert!(host_matches_exact(&plain, "web"));
    assert!(host_matches_exact(&plain, "web-01"));
    assert!(!host_matches_exact(&plain, "eb"));
    assert!(host_matches(&plain, "eb"), "fuzzy still matches substrings");
    assert!(host_matches_exact(&plain, "192.0.2.1"));
    assert!(!host_matches_exact(&plain, "192.0"));

    // Group sibling order persists through the service and the group store.
    let service = GroupService::at(dir.path());
    let prod = GroupPath::parse("Prod").expect("path");
    let staging = GroupPath::parse("Staging").expect("path");
    let archive = GroupPath::parse("Archive").expect("path");
    let mut groups =
        GroupBook::from_paths([prod.clone(), staging.clone(), archive.clone()]).expect("groups");
    GroupStore::at(dir.path())
        .save(&groups)
        .expect("save groups");
    groups = service
        .reorder_group_children(
            &groups,
            None,
            &[archive.clone(), prod.clone(), staging.clone()],
        )
        .expect("reorder groups");
    let stored_groups = GroupStore::at(dir.path()).load().expect("reload groups");
    let order: Vec<String> = stored_groups
        .children(None)
        .into_iter()
        .map(GroupPath::to_canonical)
        .collect();
    assert_eq!(order, ["Archive", "Prod", "Staging"]);
    assert!(matches!(
        service.reorder_group_children(&groups, None, &[archive.clone(), prod.clone()]),
        Err(GroupError::Groups(_))
    ));
    assert_eq!(
        GroupStore::at(dir.path())
            .load()
            .expect("refused reorder keeps stored order"),
        stored_groups
    );
}
