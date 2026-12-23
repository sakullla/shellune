//! Sync between "machines" (separate data directories) through the in-process
//! WebDAV server.
//!
//! Every machine keeps its passwords in its own [`MemorySecrets`], so the
//! credential store of the computer running the tests is never touched.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use shellune_core::{
    AuthMethodKind, ConnectionRecord, CredentialId, CredentialMeta, HostConfig, HostId, RdpConfig,
    SecretString, SerialConfig, VaultRecordVersion, VncConfig,
};
use shellune_storage::{
    AppSecret, ExportOptions, ForwardStore, GroupStore, HostStore, KdfParams, KeySource,
    KeymapEntry, KeymapPreferences, LocalData, LocalState, MemorySecrets, PassphrasePurpose,
    Platform, PlatformField, PortableError, PreferencesStore, SecretAccess, SecretStore,
    ShelluneData, SnippetStore, TrustStore, UnsealSource, VaultCipher, VaultContent,
    VaultCredentialRecord, VaultStore, VaultStoreError,
};

use crate::testing::WebDavServer;
use crate::{
    FormatSide, LastResult, REMOTE_FILE_NAME, Resolution, SyncConfig, SyncError, SyncOutcome,
    SyncService, VaultChoice, VaultChoiceKey, VaultChoiceSide, VaultConflict, VaultRecordKind,
    WebDavError,
};

const USER: &str = "alice";
const DAV_PASSWORD: &str = "dav-password-4711";
const HOST_PASSWORD: &str = "host-password-correct-horse";
const PASSPHRASE: &str = "sync passphrase of mine";
const REMOTE_PATH: &str = "Shellune/shellune-data.json";

fn scratch(name: &str) -> PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "shellune-sync-{name}-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// One machine: its data directory, its credential store and its sync service.
struct Machine {
    root: PathBuf,
    secrets: Arc<MemorySecrets>,
    service: SyncService,
}

impl Machine {
    fn new(name: &str, platform: Platform) -> Self {
        let root = scratch(name);
        std::fs::create_dir_all(&root).expect("a data directory");
        let secrets = Arc::new(MemorySecrets::new());
        let store: Arc<dyn SecretStore> = secrets.clone();
        let service = SyncService::new(LocalData::at(&root), platform, store)
            .with_kdf(KdfParams::new(64, 1, 1).expect("cheap parameters"));
        Self {
            root,
            secrets,
            service,
        }
    }

    /// Points the machine at the server's `Shellune` folder.
    fn connect(&self, server: &WebDavServer) {
        self.service
            .save_config(&SyncConfig::new(server.url(), USER))
            .expect("settings saved");
        self.service
            .set_password(Some(&SecretString::new(DAV_PASSWORD)))
            .expect("password saved");
    }

    fn config(&self) -> SyncConfig {
        self.service
            .load_config()
            .expect("readable")
            .expect("configured")
    }

    fn update_config(&self, change: impl FnOnce(&mut SyncConfig)) {
        let mut config = self.config();
        change(&mut config);
        self.service.save_config(&config).expect("saved");
    }

    fn load(&self) -> LocalState {
        LocalData::at(&self.root).load().expect("local data loads")
    }

    fn save(&self, state: &LocalState) {
        save_state(&self.root, state);
    }

    fn edit(&self, change: impl FnOnce(&mut LocalState)) {
        let mut state = self.load();
        change(&mut state);
        self.save(&state);
    }

    fn host_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .load()
            .hosts
            .records()
            .iter()
            .map(|record| record.name().to_owned())
            .collect();
        names.sort();
        names
    }

    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        tree(&self.root)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn save_state(root: &Path, state: &LocalState) {
    HostStore::at(root).save(&state.hosts).expect("hosts");
    GroupStore::at(root).save(&state.groups).expect("groups");
    ForwardStore::at(root)
        .save(&state.forwards)
        .expect("forwards");
    SnippetStore::at(root)
        .save(&state.snippets)
        .expect("snippets");
    TrustStore::at(root)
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

/// Every data file (snapshots, settings and state left out), for "nothing
/// changed" checks.
fn data_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    tree(root)
        .into_iter()
        .filter(|(path, _)| {
            let relative = path.strip_prefix(root).expect("inside");
            !relative.starts_with("snapshots")
                && relative != Path::new(crate::STATE_FILE_NAME)
                && relative != Path::new(crate::BASE_FILE_NAME)
                && relative != Path::new(crate::CONFIG_FILE_NAME)
        })
        .collect()
}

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

fn add_host(state: &mut LocalState, name: &str) -> HostId {
    let host = HostConfig::new(name, "10.0.0.1", 22, "deploy").expect("host");
    let id = host.id();
    state.hosts.insert(host).expect("inserted");
    id
}

fn remove_host(state: &mut LocalState, name: &str) {
    let id = state
        .hosts
        .records()
        .iter()
        .find(|record| record.name() == name)
        .map(ConnectionRecord::id)
        .expect("present");
    state.hosts.remove_connection(id).expect("removed");
}

fn remote_text(server: &WebDavServer) -> String {
    String::from_utf8(server.file(REMOTE_PATH).expect("a remote file")).expect("utf-8")
}

fn remote_document(server: &WebDavServer) -> ShelluneData {
    ShelluneData::from_json(&server.file(REMOTE_PATH).expect("a remote file")).expect("readable")
}

fn keymap_entry(keystroke: &str) -> KeymapEntry {
    KeymapEntry::new("palette.open", "shell", Some(keystroke.to_owned()))
}

#[track_caller]
fn expect_uploaded(outcome: Result<SyncOutcome, SyncError>) -> crate::UploadReport {
    match outcome {
        Ok(SyncOutcome::Uploaded(report)) => report,
        other => panic!("expected an upload, got {other:?}"),
    }
}

#[track_caller]
fn expect_pulled(outcome: Result<SyncOutcome, SyncError>) -> crate::PullReport {
    match outcome {
        Ok(SyncOutcome::Pulled(report)) => *report,
        other => panic!("expected a pull, got {other:?}"),
    }
}

#[track_caller]
fn expect_up_to_date(outcome: Result<SyncOutcome, SyncError>) {
    assert!(
        matches!(outcome, Ok(SyncOutcome::UpToDate)),
        "expected nothing to do, got {outcome:?}"
    );
}

#[track_caller]
fn expect_conflict(outcome: Result<SyncOutcome, SyncError>) -> crate::ConflictReport {
    match outcome {
        Ok(SyncOutcome::Conflict(report)) => report,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[test]
fn testing_the_connection_makes_the_folder_and_tells_failures_apart() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let password = SecretString::new(DAV_PASSWORD);
    let mut config = SyncConfig::new(server.url(), USER);
    config.remote_dir = "Backups/Shellune".to_owned();

    SyncService::test_connection(&config, Some(&password)).expect("the test passes");
    assert!(server.has_folder("Backups"), "{:?}", server.requests());
    assert!(server.has_folder("Backups/Shellune"));
    assert!(server.files().is_empty(), "the probe file was removed");
    // The folder exists now; testing again passes without making it.
    SyncService::test_connection(&config, Some(&password)).expect("the test passes");

    let wrong = SecretString::new("not the password");
    assert_eq!(
        SyncService::test_connection(&config, Some(&wrong)),
        Err(WebDavError::Auth { status: 401 })
    );

    server.set_read_only(true);
    assert!(matches!(
        SyncService::test_connection(&config, Some(&password)),
        Err(WebDavError::NotWritable { status: 403, .. })
    ));
    let mut missing = config.clone();
    missing.remote_dir = "Elsewhere".to_owned();
    let error = SyncService::test_connection(&missing, Some(&password)).expect_err("refused");
    assert!(
        matches!(&error, WebDavError::NotWritable { path, .. } if path == "Elsewhere"),
        "{error:?}"
    );
    server.set_read_only(false);

    server.set_offline(true);
    assert!(matches!(
        SyncService::test_connection(&config, Some(&password)),
        Err(WebDavError::Unreachable { .. })
    ));
    server.set_offline(false);

    // A port nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = closed.local_addr().expect("an address");
    drop(closed);
    let nowhere = SyncConfig::new(format!("http://{address}/dav/"), USER);
    assert!(matches!(
        SyncService::test_connection(&nowhere, Some(&password)),
        Err(WebDavError::Unreachable { .. })
    ));
}

#[test]
fn nothing_is_sent_until_a_server_is_set() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let machine = Machine::new("unconfigured", Platform::Linux);
    machine.edit(|state| {
        add_host(state, "web");
    });
    assert_eq!(
        machine.service.sync().unwrap_err(),
        SyncError::NotConfigured
    );
    assert_eq!(
        machine.service.upload().unwrap_err(),
        SyncError::NotConfigured
    );
    machine
        .service
        .save_config(&SyncConfig::default())
        .expect("saved");
    assert_eq!(
        machine.service.pull().unwrap_err(),
        SyncError::NotConfigured
    );
    assert!(server.requests().is_empty());
    assert_eq!(machine.service.state(), crate::SyncState::default());
}

#[test]
fn the_settings_file_holds_no_password() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let machine = Machine::new("settings", Platform::Windows);
    machine.connect(&server);
    machine
        .service
        .set_passphrase(Some(&SecretString::new(PASSPHRASE)))
        .expect("saved");
    let config = machine.config();
    assert!(config.auto, "automatic sync is on by default");
    let text = std::fs::read_to_string(machine.root.join(crate::CONFIG_FILE_NAME)).expect("file");
    assert!(!text.contains("sync_secrets"), "no password switch: {text}");
    assert!(!text.contains(DAV_PASSWORD), "{text}");
    assert!(!text.contains(PASSPHRASE), "{text}");
    assert_eq!(
        machine
            .secrets
            .load_app(AppSecret::WebDavPassword)
            .expect("read")
            .map(|secret| secret.expose().to_owned()),
        Some(DAV_PASSWORD.to_owned())
    );
    assert_eq!(
        machine
            .service
            .passphrase()
            .expect("read")
            .map(|secret| secret.expose().to_owned()),
        Some(PASSPHRASE.to_owned())
    );
    machine.service.set_password(None).expect("forgotten");
    assert!(machine.service.password().expect("read").is_none());
    // Without the password the server refuses, and the reason is recorded.
    assert_eq!(
        machine.service.sync().unwrap_err(),
        SyncError::Remote(WebDavError::Auth { status: 401 })
    );
    assert!(matches!(
        machine.service.state().last_result,
        Some(LastResult::Failed { .. })
    ));
}

#[test]
fn two_machines_keep_each_other_up_to_date() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("two-a", Platform::Linux);
    let b = Machine::new("two-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);

    a.edit(|state| {
        add_host(state, "web");
        add_host(state, "db");
        state.snippets.create("disk", "df -h").expect("snippet");
        state.preferences.theme = Some("dark".to_owned());
    });
    // First sync with no file in the cloud: upload.
    let report = expect_uploaded(a.service.sync());
    assert!(report.created);
    assert!(server.has_folder("Shellune"));
    let text = remote_text(&server);
    assert!(!text.contains("\"secrets\""), "{text}");
    assert_eq!(
        a.service.state().last_result,
        Some(LastResult::Uploaded),
        "the result is recorded"
    );

    // Nothing changed: only the version is looked up.
    let before = server.requests().len();
    expect_up_to_date(a.service.sync());
    let asked: Vec<String> = server.requests()[before..].to_vec();
    assert!(
        asked.iter().all(|request| request.starts_with("PROPFIND")),
        "{asked:?}"
    );

    // An empty machine pulls on its first sync.
    let pulled = expect_pulled(b.service.sync());
    assert_eq!(pulled.hosts.added, 2);
    assert_eq!(pulled.snippets.added, 1);
    assert_eq!(b.host_names(), vec!["db", "web"]);
    assert_eq!(b.load().preferences.theme.as_deref(), Some("dark"));
    expect_up_to_date(b.service.sync());

    // A change on one side reaches the other, deletions included.
    b.edit(|state| {
        add_host(state, "cache");
        remove_host(state, "db");
    });
    let report = expect_uploaded(b.service.sync());
    assert!(!report.created);
    let pulled = expect_pulled(a.service.sync());
    assert_eq!(pulled.hosts.added, 1);
    assert_eq!(pulled.hosts.removed, 1);
    assert_eq!(a.host_names(), vec!["cache", "web"]);
    assert!(pulled.state.hosts.records().len() == 2);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn keymaps_and_key_paths_stay_with_their_platform() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let windows = Machine::new("cross-windows", Platform::Windows);
    let linux = Machine::new("cross-linux", Platform::Linux);
    windows.connect(&server);
    linux.connect(&server);

    let windows_key = r"C:\Users\me\.ssh\db_ed25519";
    let linux_key = "/home/me/.ssh/db_ed25519";
    let mut db_id = None;
    let mut serial_id = None;
    windows.edit(|state| {
        let mut db = HostConfig::new("db", "10.0.0.6", 22, "postgres").expect("host");
        db.set_identity_file(Some(windows_key));
        db_id = Some(db.id());
        state.hosts.insert(db).expect("inserted");
        let serial = SerialConfig::new("console", "COM3").expect("serial");
        serial_id = Some(serial.id());
        state
            .hosts
            .insert_connection(ConnectionRecord::Serial(serial))
            .expect("inserted");
        let mut keymap = KeymapPreferences::default();
        keymap.set_for_platform("windows", vec![keymap_entry("ctrl-alt-p")]);
        state.preferences.keymap = Some(keymap);
        state.preferences.text_size = Some(125);
    });
    let (db_id, serial_id) = (db_id.expect("db"), serial_id.expect("serial"));
    expect_uploaded(windows.service.sync());

    // Linux has no section in the cloud yet: the Windows values are kept and
    // reported, and nothing of the Windows key bindings becomes Linux's.
    let pulled = expect_pulled(linux.service.sync());
    let reported: Vec<(HostId, PlatformField)> = pulled
        .fallbacks
        .iter()
        .map(|fallback| (fallback.id, fallback.field))
        .collect();
    assert!(reported.contains(&(db_id, PlatformField::IdentityFile)));
    assert!(reported.contains(&(serial_id, PlatformField::SerialDevice)));
    let state = linux.load();
    let keymap = state.preferences.keymap.clone().unwrap_or_default();
    assert!(keymap.for_platform("linux").is_empty());
    assert_eq!(state.preferences.text_size, None);

    // Linux sets its own path, device and binding, and uploads.
    linux.edit(|state| {
        let ConnectionRecord::Ssh(mut db) = state.hosts.connection(db_id).expect("db") else {
            panic!("an SSH host");
        };
        db.set_identity_file(Some(linux_key));
        state.hosts.update(db, db_id).expect("updated");
        let ConnectionRecord::Serial(mut serial) =
            state.hosts.connection(serial_id).expect("serial")
        else {
            panic!("a serial connection");
        };
        serial.set_device("/dev/ttyUSB0").expect("device");
        state
            .hosts
            .update_connection(ConnectionRecord::Serial(serial), serial_id)
            .expect("updated");
        let mut keymap = state.preferences.keymap.clone().unwrap_or_default();
        keymap.set_for_platform("linux", vec![keymap_entry("ctrl-shift-p")]);
        state.preferences.keymap = Some(keymap);
    });
    expect_uploaded(linux.service.sync());

    // The cloud file carries both sections.
    let document = remote_document(&server);
    let windows_section = document.platform(Platform::Windows).expect("windows");
    let linux_section = document.platform(Platform::Linux).expect("linux");
    assert_eq!(
        windows_section.hosts[&db_id].identity_file.as_deref(),
        Some(windows_key)
    );
    assert_eq!(
        linux_section.hosts[&db_id].identity_file.as_deref(),
        Some(linux_key)
    );
    assert_eq!(
        windows_section.keymap,
        Some(vec![keymap_entry("ctrl-alt-p")])
    );
    assert_eq!(
        linux_section.keymap,
        Some(vec![keymap_entry("ctrl-shift-p")])
    );

    // Windows takes the change but keeps its own path, device and bindings.
    expect_pulled(windows.service.sync());
    let state = windows.load();
    let Some(ConnectionRecord::Ssh(db)) = state.hosts.connection(db_id) else {
        panic!("an SSH host");
    };
    assert_eq!(db.identity_file(), Some(windows_key));
    let Some(ConnectionRecord::Serial(serial)) = state.hosts.connection(serial_id) else {
        panic!("a serial connection");
    };
    assert_eq!(serial.device(), "COM3");
    let keymap = state.preferences.keymap.clone().expect("bindings");
    assert_eq!(
        keymap.for_platform("windows"),
        &[keymap_entry("ctrl-alt-p")]
    );
    assert_eq!(state.preferences.text_size, Some(125));

    // The two views differ by design, which is not a change on either side.
    expect_up_to_date(windows.service.sync());
    expect_up_to_date(linux.service.sync());
    expect_up_to_date(windows.service.sync());

    // A Windows change keeps the Linux section in the cloud.
    windows.edit(|state| {
        add_host(state, "new-on-windows");
    });
    expect_uploaded(windows.service.sync());
    let document = remote_document(&server);
    assert_eq!(
        document.platform(Platform::Linux).expect("linux").hosts[&db_id]
            .identity_file
            .as_deref(),
        Some(linux_key)
    );
    expect_pulled(linux.service.sync());
    let state = linux.load();
    let Some(ConnectionRecord::Ssh(db)) = state.hosts.connection(db_id) else {
        panic!("an SSH host");
    };
    assert_eq!(db.identity_file(), Some(linux_key));
}

#[test]
fn a_conflict_waits_for_the_user_and_each_answer_does_what_it_says() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("conflict-a", Platform::Linux);
    let b = Machine::new("conflict-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    a.edit(|state| {
        add_host(state, "shared");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // Both change, and both change the same field of one record.
    a.edit(|state| {
        add_host(state, "a-only");
        readdress(state, "shared", "10.0.0.2");
    });
    expect_uploaded(a.service.sync());
    b.edit(|state| {
        add_host(state, "b-only");
        readdress(state, "shared", "10.0.0.3");
    });
    let b_files = data_files(&b.root);
    let remote_before = server.file(REMOTE_PATH).expect("remote");
    let report = expect_conflict(b.service.sync());
    assert!(!report.first_sync);
    assert_eq!(report.remote_platform, "linux");
    // The report names exactly where: the record, the field and both values.
    // The two added hosts are not conflicts.
    assert!(report.per_record);
    assert_eq!(report.document.len(), 1, "{:?}", report.document);
    let place = &report.document[0];
    assert_eq!(place.section, shellune_storage::ConflictSection::Host);
    assert_eq!(place.record.as_deref(), Some("shared"));
    assert_eq!(place.field, "address");
    assert_eq!(place.local.as_deref(), Some("10.0.0.3"));
    assert_eq!(place.remote.as_deref(), Some("10.0.0.2"));
    assert_eq!(data_files(&b.root), b_files, "nothing changed here");
    assert_eq!(server.file(REMOTE_PATH).expect("remote"), remote_before);
    assert!(b.service.state().has_conflict());

    // Cancel: nothing changes and the conflict stays.
    assert!(matches!(
        b.service.resolve(Resolution::Cancel),
        Ok(SyncOutcome::ConflictKept)
    ));
    assert_eq!(data_files(&b.root), b_files);
    assert_eq!(server.file(REMOTE_PATH).expect("remote"), remote_before);
    assert!(b.service.state().has_conflict());
    expect_conflict(b.service.sync());

    // Use local: the cloud file is kept here, then replaced by this machine's data.
    let report = expect_uploaded(b.service.resolve(Resolution::UseLocal));
    let kept = report.remote_snapshot.expect("the cloud file is kept");
    assert!(kept.starts_with(b.root.join("snapshots")));
    assert_eq!(
        std::fs::read(kept.join(REMOTE_FILE_NAME)).expect("kept"),
        remote_before
    );
    assert_eq!(data_files(&b.root), b_files, "local data is untouched");
    let names: Vec<String> = remote_document(&server)
        .shared()
        .hosts()
        .records()
        .iter()
        .map(|record| record.name().to_owned())
        .collect();
    assert!(names.contains(&"b-only".to_owned()));
    assert!(!names.contains(&"a-only".to_owned()));
    assert!(!b.service.state().has_conflict());
    expect_up_to_date(b.service.sync());

    // A changed meanwhile too: a conflict on its side; use the cloud's data.
    a.edit(|state| {
        add_host(state, "a-two");
        readdress(state, "shared", "10.0.0.4");
    });
    let a_hosts_before = std::fs::read(a.root.join("hosts.json")).expect("hosts");
    expect_conflict(a.service.sync());
    let pulled = expect_pulled(a.service.resolve(Resolution::UseRemote));
    assert_eq!(a.host_names(), vec!["b-only", "shared"]);
    let snapshot = pulled.snapshot.expect("the local data is kept");
    assert_eq!(
        std::fs::read(snapshot.join("hosts.json")).expect("kept"),
        a_hosts_before,
        "the replaced local data can be recovered"
    );
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn a_first_sync_with_different_data_on_both_sides_is_a_conflict() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("first-a", Platform::Linux);
    let b = Machine::new("first-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    a.edit(|state| {
        add_host(state, "from-a");
    });
    b.edit(|state| {
        add_host(state, "from-b");
    });
    expect_uploaded(a.service.sync());
    let report = expect_conflict(b.service.sync());
    assert!(report.first_sync);
    assert_eq!(b.host_names(), vec!["from-b"]);

    // Equal data on both sides is only recorded.
    let c = Machine::new("first-c", Platform::Linux);
    c.connect(&server);
    std::fs::copy(a.root.join("hosts.json"), c.root.join("hosts.json")).expect("copied");
    expect_up_to_date(c.service.sync());
    assert!(c.service.state().last_synced_hash.is_some());
    expect_up_to_date(c.service.sync());

    // An empty machine with automatic sync uploads nothing.
    let empty = Machine::new("first-empty", Platform::Linux);
    let other = WebDavServer::start(USER, DAV_PASSWORD);
    empty.connect(&other);
    expect_up_to_date(empty.service.sync());
    assert!(other.files().is_empty());
    assert_eq!(empty.service.pull().unwrap_err(), SyncError::NothingInCloud);
}

#[test]
fn upload_and_pull_only_go_one_way() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("oneway-a", Platform::Linux);
    let b = Machine::new("oneway-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    a.update_config(|config| config.auto = false);
    a.edit(|state| {
        add_host(state, "one");
    });
    expect_uploaded(a.service.upload());
    expect_pulled(b.service.pull());

    // Only the cloud changed: "upload now" does not overwrite it.
    b.edit(|state| {
        add_host(state, "two");
    });
    expect_uploaded(b.service.upload());
    expect_conflict(a.service.upload());
    expect_pulled(a.service.pull());
    assert_eq!(a.host_names(), vec!["one", "two"]);

    // Only this machine changed: "pull" does not throw the change away.
    a.edit(|state| {
        add_host(state, "three");
    });
    expect_conflict(a.service.pull());
    assert_eq!(a.host_names(), vec!["one", "three", "two"]);
    expect_uploaded(a.service.upload());
    expect_pulled(b.service.sync());
    assert_eq!(b.host_names(), vec!["one", "three", "two"]);
}

#[test]
fn remembered_host_passwords_travel_in_the_vault_under_the_webdav_password() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("secrets-a", Platform::Windows);
    let b = Machine::new("secrets-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");
    remember_in_vault(&a, web_id, HOST_PASSWORD, "device-a");
    a.secrets.clear_accesses();

    // No sync passphrase is set anywhere: the WebDAV password seals the vault,
    // and the host password travels in it (R7). No version 1 block is made.
    assert!(a.service.passphrase().expect("read").is_none());
    let report = expect_uploaded(a.service.sync());
    assert_eq!(report.secrets_included, vec![web_id]);
    assert!(report.secrets_missing.is_empty());
    let text = remote_text(&server);
    assert!(text.contains("\"vault\""), "{text}");
    assert!(!text.contains("\"secrets\""), "no version 1 block: {text}");
    assert!(!text.contains(HOST_PASSWORD));
    assert_eq!(remote_document(&server).version(), 2);
    expect_up_to_date(a.service.sync());

    // A second machine with the same account and no vault of its own gets the
    // vault, the password in it, and the host remembers it there.
    let pulled = expect_pulled(b.service.sync());
    assert!(pulled.vault_restored.is_some(), "the vault travelled");
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
    assert!(
        b.load()
            .hosts
            .connection(web_id)
            .is_some_and(|record| record.remembers_secret())
    );
    expect_up_to_date(b.service.sync());

    // A changed password is a change, and travels the same way.
    remember_in_vault(&a, web_id, "a-new-password", "device-a");
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(
        vault_password(&b, web_id).as_deref(),
        Some("a-new-password")
    );

    // Neither machine asked the credential store for a host's entry, and none
    // was written (R4).
    for machine in [&a, &b] {
        assert!(
            host_entry_accesses(machine).is_empty(),
            "{:?}",
            machine.secrets.accesses()
        );
        assert!(machine.secrets.is_empty());
    }
    for machine in [&a, &b] {
        let state_text =
            std::fs::read_to_string(machine.root.join(crate::STATE_FILE_NAME)).expect("state");
        assert!(!state_text.contains(HOST_PASSWORD));
        assert!(!state_text.contains("a-new-password"));
    }
}

#[test]
fn a_machine_that_never_migrated_a_host_keeps_the_other_machines_password() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("unmigrated-a", Platform::Linux);
    let b = Machine::new("unmigrated-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    // A remembers the host's password only in its old system-store entry and
    // has no vault at all.
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");
    a.secrets
        .seed_legacy_host(web_id, &SecretString::new("legacy-password"));
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // B keeps the password in its vault and syncs it.
    b.edit(|state| {
        let mut web = state.hosts.host(web_id).expect("arrived").clone();
        web.set_remember_secret(true);
        state.hosts.update(web, web_id).expect("updated");
    });
    remember_in_vault(&b, web_id, HOST_PASSWORD, "device-b");
    expect_uploaded(b.service.sync());

    // A changes a record and syncs: it has no record of the password, which is
    // not a deletion, so B's password stays everywhere — and A's old entry is
    // never read for the sync.
    a.secrets.clear_accesses();
    a.edit(|state| {
        add_host(state, "db");
    });
    a.service.sync().expect("A syncs");
    assert!(
        host_entry_accesses(&a).is_empty(),
        "{:?}",
        a.secrets.accesses()
    );
    assert!(a.secrets.holds_legacy_host(web_id), "the old entry stays");
    assert_eq!(
        vault_password(&a, web_id).as_deref(),
        Some(HOST_PASSWORD),
        "A got the vault, with B's password in it"
    );
    assert!(
        a.load()
            .hosts
            .connection(web_id)
            .is_some_and(|record| record.remembers_secret()),
        "A's mark stays"
    );
    b.service.sync().expect("B syncs");
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
    assert!(
        b.load()
            .hosts
            .connection(web_id)
            .is_some_and(|record| record.remembers_secret()),
        "B's mark stays"
    );
    assert!(b.host_names().contains(&"db".to_owned()));
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn a_vault_without_any_unseal_secret_for_the_cloud_is_never_uploaded() {
    let server = WebDavServer::start(USER, "");
    let a = Machine::new("no-secret-a", Platform::Linux);
    connect_passwordless(&a, &server);
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");

    // Without a vault, the data syncs alone, and no vault is made for it.
    expect_uploaded(a.service.sync());
    assert!(!vault_store(&a).exists());
    let before = remote_text(&server);

    // A password in the vault, no WebDAV password and no passphrase: the
    // sync stops before uploading anything secret (R7).
    remember_in_vault(&a, web_id, HOST_PASSWORD, "device-a");
    assert_eq!(a.service.sync().unwrap_err(), SyncError::PassphraseMissing);
    let text = remote_text(&server);
    assert_eq!(text, before, "nothing was uploaded");
    assert!(!text.contains("\"vault\""), "{text}");
    assert!(!text.contains("\"secrets\""), "{text}");
    assert!(!text.contains(HOST_PASSWORD));
}

#[test]
fn a_failure_keeps_local_data_and_the_next_sync_recovers() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("offline-a", Platform::Linux);
    let b = Machine::new("offline-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    a.edit(|state| {
        add_host(state, "first");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // Offline: the change stays here and the failure is recorded.
    server.set_offline(true);
    a.edit(|state| {
        add_host(state, "while-offline");
    });
    let files = data_files(&a.root);
    let error = a.service.sync().expect_err("offline");
    assert!(
        matches!(error, SyncError::Remote(WebDavError::Unreachable { .. })),
        "{error:?}"
    );
    assert_eq!(data_files(&a.root), files);
    let state = a.service.state();
    assert!(matches!(
        state.last_result,
        Some(LastResult::Failed { ref reason }) if reason.contains("reached")
    ));
    // A pull while offline does not touch the other machine either.
    let b_files = data_files(&b.root);
    assert!(b.service.sync().is_err());
    assert_eq!(data_files(&b.root), b_files);

    // Back online: the next sync uploads the change made while offline.
    server.set_offline(false);
    expect_uploaded(a.service.sync());
    assert_eq!(a.service.state().last_result, Some(LastResult::Uploaded));
    expect_pulled(b.service.sync());
    assert_eq!(b.host_names(), vec!["first", "while-offline"]);

    // A server that refuses writes fails the same way and loses nothing.
    server.set_read_only(true);
    a.edit(|state| {
        add_host(state, "read-only");
    });
    let error = a.service.sync().expect_err("refused");
    assert!(
        matches!(error, SyncError::Remote(WebDavError::NotWritable { .. })),
        "{error:?}"
    );
    server.set_read_only(false);
    expect_uploaded(a.service.sync());
}

#[test]
fn a_write_refused_because_the_file_changed_is_decided_again() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("race-a", Platform::Linux);
    a.connect(&server);
    a.edit(|state| {
        add_host(state, "one");
    });
    expect_uploaded(a.service.sync());
    a.edit(|state| {
        add_host(state, "two");
    });
    let before = server.requests().len();
    server.fail_next_put();
    expect_uploaded(a.service.sync());
    let puts = server.requests()[before..]
        .iter()
        .filter(|request| request.starts_with("PUT"))
        .count();
    assert_eq!(
        puts, 2,
        "the refused write and the one after deciding again"
    );
    expect_up_to_date(a.service.sync());

    // A real change by another client between the look-up and the write is not
    // overwritten: the stale tag is refused.
    let b = Machine::new("race-b", Platform::Linux);
    b.connect(&server);
    expect_pulled(b.service.sync());
    b.edit(|state| {
        add_host(state, "three");
    });
    expect_uploaded(b.service.sync());
    let client = crate::WebDavClient::new(
        &server.url(),
        "Shellune",
        USER,
        Some(&SecretString::new(DAV_PASSWORD)),
    )
    .expect("client");
    let stale = a.service.state().last_remote_etag.expect("a tag");
    assert_eq!(
        client.put(b"{}", &crate::Precondition::IfMatch(stale)),
        Err(WebDavError::Conflict)
    );
    assert_eq!(
        client.put(b"{}", &crate::Precondition::IfAbsent),
        Err(WebDavError::Conflict)
    );
}

#[test]
fn a_server_without_entity_tags_still_syncs() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    server.set_etags(false);
    let a = Machine::new("no-tags-a", Platform::Linux);
    let b = Machine::new("no-tags-b", Platform::Linux);
    a.connect(&server);
    b.connect(&server);
    a.edit(|state| {
        add_host(state, "one");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
    b.edit(|state| {
        add_host(state, "two");
    });
    expect_uploaded(b.service.sync());
    expect_pulled(a.service.sync());
    assert_eq!(a.host_names(), vec!["one", "two"]);
}

#[test]
fn a_damaged_or_newer_cloud_file_is_never_applied_or_overwritten() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("damaged", Platform::Linux);
    a.connect(&server);
    a.edit(|state| {
        add_host(state, "mine");
    });
    expect_uploaded(a.service.sync());

    let newer = remote_text(&server).replacen("\"version\": 1", "\"version\": 99", 1);
    server.put_file(REMOTE_PATH, newer.as_bytes());
    a.edit(|state| {
        add_host(state, "more");
    });
    let files = data_files(&a.root);
    let error = a.service.sync().unwrap_err();
    assert!(
        matches!(
            error,
            SyncError::NewerFormat {
                side: FormatSide::Remote,
                dataset: None,
                found: 99,
                ..
            }
        ),
        "{error}"
    );
    assert!(error.is_newer_format());
    assert_eq!(data_files(&a.root), files);
    assert_eq!(
        remote_text(&server),
        newer,
        "a newer file is not overwritten"
    );
    // Choosing this machine's data does not overwrite it either (R7): the file is
    // not damaged, it holds data this build cannot read.
    let error = a
        .service
        .resolve(Resolution::UseLocal)
        .expect_err("a newer cloud file is never replaced");
    assert!(error.is_newer_format(), "{error}");
    assert_eq!(remote_text(&server), newer, "the cloud file is unchanged");
    assert_eq!(data_files(&a.root), files);

    server.put_file(REMOTE_PATH, b"{ not json");
    assert!(matches!(
        a.service.sync().unwrap_err(),
        SyncError::RemoteDocument(PortableError::NotShelluneData { .. })
    ));
    assert_eq!(data_files(&a.root), files);

    // The user may still choose this machine's data; the damaged file is kept.
    let report = expect_uploaded(a.service.resolve(Resolution::UseLocal));
    let kept = report.remote_snapshot.expect("kept");
    assert_eq!(
        std::fs::read(kept.join(REMOTE_FILE_NAME)).expect("kept"),
        b"{ not json"
    );
    assert_eq!(
        remote_document(&server).shared().hosts().connection_count(),
        2
    );
    assert!(!a.files().is_empty());
}

#[test]
fn a_newer_data_set_in_the_cloud_pauses_with_its_name_and_changes_nothing() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("newer-set", Platform::Linux);
    a.connect(&server);
    a.edit(|state| {
        add_host(state, "mine");
    });
    expect_uploaded(a.service.sync());

    let future_version = shellune_storage::MAX_FORMAT_VERSION + 1;
    let mut value: serde_json::Value =
        serde_json::from_str(&remote_text(&server)).expect("the cloud file is JSON");
    value["shared"]["hosts"]["version"] = serde_json::json!(future_version);
    value["shared"]["hosts"]["a_later_field"] = serde_json::json!(true);
    let newer = serde_json::to_string_pretty(&value).expect("encodes");
    server.put_file(REMOTE_PATH, newer.as_bytes());
    a.edit(|state| {
        add_host(state, "more");
    });
    let files = data_files(&a.root);

    for attempt in [a.service.sync(), a.service.upload(), a.service.pull()] {
        let error = attempt.expect_err("nothing is synced");
        assert!(
            matches!(
                error,
                SyncError::NewerFormat {
                    side: FormatSide::Remote,
                    dataset: Some("hosts"),
                    found,
                    ..
                } if found == future_version
            ),
            "{error}"
        );
        assert!(error.to_string().contains("hosts"), "{error}");
        assert!(error.to_string().contains("update Shellune"), "{error}");
    }
    assert!(
        a.service
            .resolve(Resolution::UseLocal)
            .expect_err("refused")
            .is_newer_format()
    );
    assert_eq!(remote_text(&server), newer, "the cloud file is unchanged");
    assert_eq!(data_files(&a.root), files, "nothing here is changed");
}

#[test]
fn a_newer_data_file_on_this_machine_pauses_and_uploads_nothing() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("newer-local", Platform::Linux);
    a.connect(&server);
    a.edit(|state| {
        add_host(state, "mine");
    });
    expect_uploaded(a.service.sync());
    let cloud = remote_text(&server);

    let newer = r#"{"version":7,"snippets":[],"something_new":true}"#;
    std::fs::write(a.root.join(shellune_storage::SNIPPETS_FILE_NAME), newer).expect("write");
    let error = a.service.sync().expect_err("nothing is synced");
    assert!(
        matches!(
            error,
            SyncError::NewerFormat {
                side: FormatSide::Local,
                dataset: Some("snippets"),
                found: 7,
                ..
            }
        ),
        "{error}"
    );
    assert!(error.to_string().contains("on this machine"), "{error}");
    assert!(
        a.service
            .resolve(Resolution::UseLocal)
            .expect_err("refused")
            .is_newer_format()
    );
    assert_eq!(remote_text(&server), cloud, "the cloud file is unchanged");
    assert_eq!(
        std::fs::read_to_string(a.root.join(shellune_storage::SNIPPETS_FILE_NAME))
            .expect("still there"),
        newer,
        "the newer file is left as it was"
    );
}

// ---------------------------------------------------------------------------
// Merging when one side only connected to hosts
// ---------------------------------------------------------------------------

#[track_caller]
fn expect_merged(outcome: Result<SyncOutcome, SyncError>) -> crate::PullReport {
    match outcome {
        Ok(SyncOutcome::Merged(report)) => *report,
        other => panic!("expected a merge, got {other:?}"),
    }
}

fn id_of(state: &LocalState, name: &str) -> HostId {
    state
        .hosts
        .records()
        .iter()
        .find(|record| record.name() == name)
        .map(ConnectionRecord::id)
        .expect("present")
}

/// Records a connection to `name` at `at`, the way the application does after a
/// session opens.
fn connect_to(state: &mut LocalState, name: &str, at: u64) {
    let id = id_of(state, name);
    state.hosts.record_connection(id, at).expect("recorded");
}

/// Changes the address of `name`: a change of the records, not of the recents.
fn readdress(state: &mut LocalState, name: &str, address: &str) {
    let id = id_of(state, name);
    let ConnectionRecord::Ssh(mut host) = state.hosts.connection(id).expect("present") else {
        panic!("an SSH host");
    };
    host.set_address(address).expect("address");
    state.hosts.update(host, id).expect("updated");
}

fn address_of(machine: &Machine, name: &str) -> String {
    let state = machine.load();
    let id = id_of(&state, name);
    match state.hosts.connection(id).expect("present") {
        ConnectionRecord::Ssh(host) => host.address().to_owned(),
        other => panic!("an SSH host, got {other:?}"),
    }
}

/// When `name` was last reached and how often, as `book` remembers it.
fn recent_in(book: &shellune_storage::HostBook, name: &str) -> Option<(u64, u32)> {
    let id = book
        .records()
        .iter()
        .find(|record| record.name() == name)
        .map(ConnectionRecord::id)?;
    book.recent_of(id)
        .map(|recent| (recent.last_connected_unix(), recent.connections()))
}

fn recent_of(machine: &Machine, name: &str) -> Option<(u64, u32)> {
    recent_in(&machine.load().hosts, name)
}

fn remote_recent(server: &WebDavServer, name: &str) -> Option<(u64, u32)> {
    recent_in(remote_document(server).shared().hosts(), name)
}

fn puts_since(server: &WebDavServer, before: usize) -> usize {
    server.requests()[before..]
        .iter()
        .filter(|request| request.starts_with("PUT"))
        .count()
}

/// Two machines that synced `web` and `db`.
fn synced_pair(name: &str, server: &WebDavServer) -> (Machine, Machine) {
    let a = Machine::new(&format!("{name}-a"), Platform::Linux);
    let b = Machine::new(&format!("{name}-b"), Platform::Linux);
    a.connect(server);
    b.connect(server);
    a.edit(|state| {
        add_host(state, "web");
        add_host(state, "db");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    (a, b)
}

#[test]
fn connecting_here_while_the_cloud_changed_records_merges_without_a_conflict() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-remote", &server);

    // Scenario one: A changes `web` and uploads; B only connected to `db`.
    a.edit(|state| readdress(state, "web", "10.9.9.9"));
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "db", 1_700_000_500));
    let b_hosts_before = std::fs::read(b.root.join("hosts.json")).expect("hosts");
    let report = expect_merged(b.service.sync());
    assert_eq!(address_of(&b, "web"), "10.9.9.9", "A's change arrived");
    assert_eq!(recent_of(&b, "db"), Some((1_700_000_500, 1)), "B's kept");
    assert_eq!(remote_recent(&server, "db"), Some((1_700_000_500, 1)));
    assert_eq!(report.hosts.updated, 1);
    assert_eq!(
        report.state,
        b.load(),
        "the report holds the data as written"
    );
    // The data replaced here is kept.
    let snapshot = report.snapshot.expect("a snapshot");
    assert!(
        snapshot.to_string_lossy().contains("sync-merge"),
        "{snapshot:?}"
    );
    assert_eq!(
        std::fs::read(snapshot.join("hosts.json")).expect("kept"),
        b_hosts_before
    );
    let state = b.service.state();
    assert!(!state.has_conflict());
    assert_eq!(state.last_result, Some(LastResult::UpToDate));
    expect_up_to_date(b.service.sync());
    // A sees B's recent connection.
    expect_pulled(a.service.sync());
    assert_eq!(recent_of(&a, "db"), Some((1_700_000_500, 1)));
    expect_up_to_date(a.service.sync());

    // Scenario three: A only connects; B changes `db` and uploads.
    a.edit(|state| connect_to(state, "web", 1_700_000_600));
    b.edit(|state| readdress(state, "db", "10.8.8.8"));
    expect_uploaded(b.service.sync());
    expect_merged(a.service.sync());
    assert_eq!(address_of(&a, "db"), "10.8.8.8");
    assert_eq!(recent_of(&a, "web"), Some((1_700_000_600, 1)));
    assert_eq!(remote_recent(&server, "web"), Some((1_700_000_600, 1)));
    expect_pulled(b.service.sync());
    // Both machines end with the same records and recents.
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn records_changed_here_keep_the_recents_connected_in_the_cloud() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-local", &server);

    // B only connects and uploads; A changes a record meanwhile.
    b.edit(|state| connect_to(state, "db", 1_700_000_700));
    expect_uploaded(b.service.sync());
    a.edit(|state| {
        readdress(state, "web", "10.7.7.7");
        connect_to(state, "web", 1_700_000_800);
    });
    let report = expect_merged(a.service.sync());
    assert!(
        report.snapshot.is_some(),
        "the recents written here are kept"
    );
    assert_eq!(address_of(&a, "web"), "10.7.7.7", "A's change stays");
    assert_eq!(recent_of(&a, "db"), Some((1_700_000_700, 1)), "B's arrived");
    assert_eq!(recent_of(&a, "web"), Some((1_700_000_800, 1)));
    // The cloud holds A's change and both recents.
    let document = remote_document(&server);
    assert_eq!(document.source_platform(), "linux");
    assert_eq!(remote_recent(&server, "db"), Some((1_700_000_700, 1)));
    assert_eq!(remote_recent(&server, "web"), Some((1_700_000_800, 1)));
    expect_up_to_date(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(address_of(&b, "web"), "10.7.7.7");
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(b.service.sync());
    expect_up_to_date(a.service.sync());
}

#[test]
fn both_sides_only_connecting_keep_the_later_entry_per_host() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-recents", &server);

    // Scenario two: both only connect, partly to the same host.
    a.edit(|state| {
        connect_to(state, "web", 100);
        connect_to(state, "db", 300);
    });
    expect_uploaded(a.service.sync());
    b.edit(|state| {
        connect_to(state, "web", 200);
        connect_to(state, "db", 50);
    });
    expect_merged(b.service.sync());
    assert_eq!(recent_of(&b, "web"), Some((200, 1)), "B's is later");
    assert_eq!(recent_of(&b, "db"), Some((300, 1)), "A's is later");
    assert_eq!(remote_recent(&server, "web"), Some((200, 1)));
    expect_pulled(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());

    // When the cloud's entries are the later ones it already holds the result:
    // nothing is uploaded.
    a.edit(|state| connect_to(state, "web", 400));
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "web", 350));
    let before = server.requests().len();
    expect_merged(b.service.sync());
    assert_eq!(puts_since(&server, before), 0, "{:?}", server.requests());
    assert_eq!(recent_of(&b, "web"), Some((400, 2)));
    expect_up_to_date(b.service.sync());
    expect_up_to_date(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
}

#[test]
fn both_sides_changing_records_merge_by_record_and_conflict_only_on_one_field() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-conflict", &server);
    // Different records changed on each side: both changes are kept.
    a.edit(|state| {
        readdress(state, "web", "10.1.1.1");
        connect_to(state, "web", 1_000);
    });
    expect_uploaded(a.service.sync());
    b.edit(|state| {
        readdress(state, "db", "10.2.2.2");
        connect_to(state, "db", 2_000);
    });
    expect_merged(b.service.sync());
    assert_eq!(address_of(&b, "web"), "10.1.1.1", "A's change arrived");
    assert_eq!(address_of(&b, "db"), "10.2.2.2", "B's change stayed");
    expect_pulled(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);

    // The same field of one host changed on both sides: a conflict that names
    // it, and nothing is written until it is answered.
    a.edit(|state| readdress(state, "web", "10.5.5.5"));
    expect_uploaded(a.service.sync());
    b.edit(|state| readdress(state, "web", "10.3.3.3"));
    let files = data_files(&b.root);
    let remote_before = server.file(REMOTE_PATH).expect("remote");
    let report = expect_conflict(b.service.sync());
    assert_eq!(data_files(&b.root), files, "nothing changed here");
    assert_eq!(server.file(REMOTE_PATH).expect("remote"), remote_before);
    assert!(report.per_record);
    let [place] = report.document.as_slice() else {
        panic!("one place: {:?}", report.document);
    };
    assert_eq!(place.record.as_deref(), Some("web"));
    assert_eq!(place.field, "address");
    // Answered on its own: this machine's value is kept and travels.
    let answers =
        std::collections::BTreeMap::from([(place.key.clone(), shellune_storage::MergeSide::Local)]);
    expect_merged(b.service.resolve_records(&[], &answers));
    assert_eq!(address_of(&b, "web"), "10.3.3.3");
    expect_pulled(a.service.sync());
    assert_eq!(address_of(&a, "web"), "10.3.3.3");
    expect_up_to_date(b.service.sync());
    // "Upload now" and "pull" never merge, even when only recents differ here.
    let c = Machine::new("merge-conflict-c", Platform::Linux);
    c.connect(&server);
    expect_pulled(c.service.sync());
    c.edit(|state| connect_to(state, "db", 3_000));
    a.edit(|state| readdress(state, "db", "10.4.4.4"));
    expect_uploaded(a.service.sync());
    expect_conflict(c.service.upload());
    expect_conflict(c.service.pull());
}

#[test]
fn a_state_from_before_the_merge_keeps_the_conflict_rule_once() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-old-state", &server);
    // The state an older build wrote has no fingerprint without recents.
    let store = crate::SyncStateStore::at(&b.root);
    let mut state = store.load();
    assert!(state.last_synced_core_hash.is_some());
    assert!(state.last_remote_core_hash.is_some());
    state.last_synced_core_hash = None;
    state.last_remote_core_hash = None;
    store.save(&state).expect("saved");
    let text = std::fs::read_to_string(store.path()).expect("state");
    assert!(!text.contains("core_hash"), "{text}");

    a.edit(|state| readdress(state, "web", "10.5.5.5"));
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "db", 1_000));
    expect_conflict(b.service.sync());
    expect_pulled(b.service.resolve(Resolution::UseRemote));
    assert!(b.service.state().last_synced_core_hash.is_some());
    assert!(b.service.state().last_remote_core_hash.is_some());

    // From now on the merge applies.
    a.edit(|state| readdress(state, "web", "10.6.6.6"));
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "db", 2_000));
    expect_merged(b.service.sync());
    assert_eq!(address_of(&b, "web"), "10.6.6.6");
    assert_eq!(recent_of(&b, "db"), Some((2_000, 1)));
}

/// A Windows machine and a Linux machine that synced `web` and `db` (Windows
/// uploaded them, Linux pulled them).
fn synced_cross_platform_pair(name: &str, server: &WebDavServer) -> (Machine, Machine) {
    let windows = Machine::new(&format!("{name}-windows"), Platform::Windows);
    let linux = Machine::new(&format!("{name}-linux"), Platform::Linux);
    windows.connect(server);
    linux.connect(server);
    windows.edit(|state| {
        add_host(state, "web");
        add_host(state, "db");
    });
    expect_uploaded(windows.service.sync());
    expect_pulled(linux.service.sync());
    (windows, linux)
}

#[test]
fn across_platforms_a_cloud_that_only_connected_merges_with_records_changed_here() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_cross_platform_pair("merge-cross-remote", &server);

    // Linux B changes a record; Windows A only connects and uploads. The cloud
    // was last written by Windows, so its Linux view never equalled B's data.
    b.edit(|state| readdress(state, "web", "10.3.0.1"));
    a.edit(|state| connect_to(state, "db", 1_700_001_000));
    expect_uploaded(a.service.sync());
    let report = expect_merged(b.service.sync());
    assert!(report.snapshot.is_some());
    assert_eq!(address_of(&b, "web"), "10.3.0.1", "B's change stays");
    assert_eq!(recent_of(&b, "db"), Some((1_700_001_000, 1)), "A's arrived");
    assert_eq!(remote_recent(&server, "db"), Some((1_700_001_000, 1)));
    expect_up_to_date(b.service.sync());
    expect_pulled(a.service.sync());
    assert_eq!(address_of(&a, "web"), "10.3.0.1");
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());

    // The same after B pulled a record A added on the other platform.
    a.edit(|state| {
        add_host(state, "cache");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    b.edit(|state| readdress(state, "cache", "10.3.0.2"));
    a.edit(|state| connect_to(state, "web", 1_700_001_100));
    expect_uploaded(a.service.sync());
    expect_merged(b.service.sync());
    assert_eq!(address_of(&b, "cache"), "10.3.0.2");
    assert_eq!(recent_of(&b, "web"), Some((1_700_001_100, 1)));
    expect_pulled(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);

    // One field changed differently on both platforms is still a conflict.
    a.edit(|state| readdress(state, "web", "10.3.0.3"));
    expect_uploaded(a.service.sync());
    b.edit(|state| readdress(state, "web", "10.3.0.4"));
    let report = expect_conflict(b.service.sync());
    assert_eq!(report.document.len(), 1, "{:?}", report.document);
}

#[test]
fn across_platforms_connecting_here_merges_with_records_changed_in_the_cloud() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_cross_platform_pair("merge-cross-local", &server);

    // Windows A only connects; Linux B changes a record and uploads.
    a.edit(|state| connect_to(state, "web", 1_700_002_000));
    b.edit(|state| readdress(state, "db", "10.4.0.1"));
    expect_uploaded(b.service.sync());
    expect_merged(a.service.sync());
    assert_eq!(address_of(&a, "db"), "10.4.0.1", "B's change arrived");
    assert_eq!(recent_of(&a, "web"), Some((1_700_002_000, 1)), "A's kept");
    assert_eq!(remote_recent(&server, "web"), Some((1_700_002_000, 1)));
    expect_up_to_date(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(b.service.sync());

    // The other way round: Linux B only connects and uploads; Windows A changes
    // a record.
    b.edit(|state| connect_to(state, "db", 1_700_002_100));
    expect_uploaded(b.service.sync());
    a.edit(|state| readdress(state, "web", "10.4.0.2"));
    expect_merged(a.service.sync());
    assert_eq!(address_of(&a, "web"), "10.4.0.2");
    assert_eq!(recent_of(&a, "db"), Some((1_700_002_100, 1)));
    expect_pulled(b.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn the_same_records_on_both_sides_merge_whatever_the_last_sync_recorded() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-same-core", &server);
    // Both sides made the same change to the records (as after a merge whose
    // upload went through but whose local write did not) and connected
    // differently: nothing of either side's records can be lost.
    a.edit(|state| {
        readdress(state, "web", "10.5.0.1");
        connect_to(state, "web", 100);
    });
    expect_uploaded(a.service.sync());
    b.edit(|state| {
        readdress(state, "web", "10.5.0.1");
        connect_to(state, "db", 200);
    });
    expect_merged(b.service.sync());
    assert_eq!(address_of(&b, "web"), "10.5.0.1");
    assert_eq!(recent_of(&b, "web"), Some((100, 1)));
    assert_eq!(recent_of(&b, "db"), Some((200, 1)));
    expect_pulled(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
}

#[test]
fn a_failed_or_refused_merge_upload_leaves_this_machine_as_it_was() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("merge-failure", &server);
    a.edit(|state| readdress(state, "web", "10.9.9.1"));
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "db", 1_000));
    let files = data_files(&b.root);

    // The server refuses the write: nothing was written here.
    server.set_read_only(true);
    let error = b.service.sync().expect_err("refused");
    assert!(
        matches!(error, SyncError::Remote(WebDavError::NotWritable { .. })),
        "{error:?}"
    );
    assert_eq!(data_files(&b.root), files);
    server.set_read_only(false);

    // A write refused because the file changed decides again and then merges.
    let before = server.requests().len();
    server.fail_next_put();
    expect_merged(b.service.sync());
    assert_eq!(puts_since(&server, before), 2);
    assert_eq!(address_of(&b, "web"), "10.9.9.1");
    assert_eq!(recent_of(&b, "db"), Some((1_000, 1)));
    assert_eq!(remote_recent(&server, "db"), Some((1_000, 1)));
    expect_up_to_date(b.service.sync());
    expect_pulled(a.service.sync());
    assert_eq!(a.load().hosts, b.load().hosts);
}

#[test]
fn a_host_password_changed_in_the_cloud_merges_with_records_changed_here() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("merge-secrets-a", Platform::Linux);
    let b = Machine::new("merge-secrets-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let mut web_id = None;
    a.edit(|state| {
        web_id = Some(add_password_host(state, "web"));
        add_host(state, "db");
    });
    let web_id = web_id.expect("web");
    remember_in_vault(&a, web_id, "first", "device-a");
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some("first"));

    // A changes only the password; B changes a record. The password is a
    // vault record of its own, so the two changes merge (ADR-6): B keeps its
    // record and takes the cloud's password, and nothing older travels back.
    remember_in_vault(&a, web_id, "second", "device-a");
    expect_uploaded(a.service.sync());
    b.edit(|state| {
        readdress(state, "db", "10.1.2.3");
        connect_to(state, "db", 1_000);
    });
    expect_merged(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some("second"));
    assert_eq!(address_of(&b, "db"), "10.1.2.3");
    expect_up_to_date(b.service.sync());
    expect_pulled(a.service.sync());
    assert_eq!(address_of(&a, "db"), "10.1.2.3");
    assert_eq!(vault_password(&a, web_id).as_deref(), Some("second"));

    // When B only connected, the cloud's password is taken with the merge.
    remember_in_vault(&a, web_id, "third", "device-a");
    expect_uploaded(a.service.sync());
    b.edit(|state| connect_to(state, "web", 2_000));
    expect_merged(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some("third"));
    assert_eq!(recent_of(&b, "web"), Some((2_000, 1)));
    assert_eq!(remote_recent(&server, "web"), Some((2_000, 1)));
    expect_up_to_date(b.service.sync());
    expect_pulled(a.service.sync());
    assert_eq!(vault_password(&a, web_id).as_deref(), Some("third"));
    expect_up_to_date(a.service.sync());

    // The same password changed differently on both sides is a conflict the
    // user settles, named after its host, and nothing is written meanwhile.
    remember_in_vault(&a, web_id, "fourth-a", "device-a");
    expect_uploaded(a.service.sync());
    remember_in_vault(&b, web_id, "fourth-b", "device-b");
    let files = data_files(&b.root);
    let remote_before = server.file(REMOTE_PATH).expect("remote");
    let conflicts = expect_vault_conflict(b.service.sync(), 1);
    match &conflicts[0] {
        VaultConflict::Record { kind, id, name, .. } => {
            assert_eq!(*kind, VaultRecordKind::HostSecret);
            assert_eq!(id, &web_id.to_string());
            assert_eq!(name, "web");
        }
        other => panic!("expected a host password conflict, got {other:?}"),
    }
    assert_eq!(data_files(&b.root), files);
    assert_eq!(server.file(REMOTE_PATH).expect("remote"), remote_before);
    b.service
        .resolve_vault(&[VaultChoice {
            key: VaultChoiceKey::Record {
                kind: VaultRecordKind::HostSecret,
                id: web_id.to_string(),
            },
            side: VaultChoiceSide::Remote,
        }])
        .expect("settled");
    assert_eq!(vault_password(&b, web_id).as_deref(), Some("fourth-a"));
}

/// Adds an SSH host that signs in with a password this machine does not
/// remember.
fn add_unremembered_password_host(state: &mut LocalState, name: &str) -> HostId {
    let id = add_password_host(state, name);
    let mut host = state.hosts.host(id).expect("added").clone();
    host.set_remember_secret(false);
    state.hosts.update(host, id).expect("updated");
    id
}

fn remembers(machine: &Machine, host: HostId) -> bool {
    machine
        .load()
        .hosts
        .connection(host)
        .is_some_and(|record| record.remembers_secret())
}

#[test]
fn a_password_remembered_elsewhere_is_remembered_here_after_a_merge() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("merge-remember-a", Platform::Linux);
    let b = Machine::new("merge-remember-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let mut web_id = None;
    a.edit(|state| {
        web_id = Some(add_unremembered_password_host(state, "web"));
        add_host(state, "db");
    });
    let web_id = web_id.expect("web");
    create_vault(&a, |_| {});
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    assert!(!remembers(&b, web_id));

    // B remembers web's password; the shared records do not change, only the
    // vault does. A meanwhile changes another record.
    b.edit(|state| {
        let mut web = state.hosts.host(web_id).expect("arrived").clone();
        web.set_remember_secret(true);
        state.hosts.update(web, web_id).expect("updated");
    });
    remember_in_vault(&b, web_id, HOST_PASSWORD, "device-b");
    expect_uploaded(b.service.sync());
    a.edit(|state| readdress(state, "db", "10.1.2.3"));

    // A's sync merges the vaults and keeps its record: web's password is in
    // A's vault, and A remembers it as B does.
    a.service.sync().expect("A syncs");
    assert_eq!(vault_password(&a, web_id).as_deref(), Some(HOST_PASSWORD));
    assert!(remembers(&a, web_id), "A remembers the arrived password");
    assert_eq!(address_of(&a, "db"), "10.1.2.3");
    expect_up_to_date(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(address_of(&b, "db"), "10.1.2.3");
    assert!(remembers(&b, web_id));
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
    for machine in [&a, &b] {
        assert!(
            host_entry_accesses(machine).is_empty(),
            "{:?}",
            machine.secrets.accesses()
        );
    }
}

#[test]
fn a_forgotten_host_password_travels_and_is_removed_on_the_other_machine() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("tombstone-a", Platform::Linux);
    let b = Machine::new("tombstone-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");
    remember_in_vault(&a, web_id, HOST_PASSWORD, "device-a");
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));

    // A stops remembering web's password, as the host form does: the record
    // no longer remembers and the vault keeps a tombstone.
    a.edit(|state| {
        let mut web = state.hosts.host(web_id).expect("kept").clone();
        web.set_remember_secret(false);
        state.hosts.update(web, web_id).expect("updated");
    });
    let mut content = open_vault(&a);
    assert!(content.remove_host_secret(web_id));
    save_vault(&a, &content);
    a.service.sync().expect("A syncs");

    // The deletion travels: B's vault no longer holds the password, and keeps
    // the tombstone so an older copy cannot bring it back.
    b.service.sync().expect("B syncs");
    assert_eq!(vault_password(&b, web_id), None);
    assert_eq!(
        open_vault(&b).host_secret_state(web_id),
        shellune_storage::HostSecretState::Tombstoned
    );
    assert!(!remote_text(&server).contains(HOST_PASSWORD));
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
    assert_eq!(vault_password(&a, web_id), None);
}

#[test]
fn a_cloud_vault_that_lost_a_synced_host_password_is_refused() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("lost-host-secret-a", Platform::Linux);
    let b = Machine::new("lost-host-secret-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");
    remember_in_vault(&a, web_id, HOST_PASSWORD, "device-a");
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // The cloud's vault is replaced by one of the same vault, at a later
    // version, that no longer holds web's password record at all: not a
    // deletion (that would be a tombstone), a lost record.
    let vault_id = remote_document(&server)
        .vault()
        .expect("the vault travelled")
        .vault_id()
        .to_owned();
    let mut lost = VaultContent::new();
    lost.insert_credential(credential_named(
        CredentialId::new(),
        "Other",
        9,
        VAULT_SECRET,
    ))
    .expect("inserts");
    let cipher = VaultCipher::seal(
        &lost,
        Some(&vault_id),
        &[KeySource::Passphrase {
            purpose: PassphrasePurpose::WebDavPassword,
            value: SecretString::new(DAV_PASSWORD),
        }],
        cheap_kdf(),
    )
    .expect("seals");
    let mut options = ExportOptions::new(Platform::Linux);
    options.kdf = cheap_kdf();
    let replaced =
        ShelluneData::export_from_vault(&a.load(), &options.with_vault(cipher), None, None)
            .expect("exports")
            .document
            .to_json()
            .expect("json");
    server.put_file(REMOTE_PATH, &replaced);

    let files = data_files(&b.root);
    match b.service.sync().unwrap_err() {
        SyncError::Vault(VaultStoreError::Invalid { reason }) => {
            assert!(reason.contains("no longer holds every record"), "{reason}");
        }
        other => panic!("expected the lost record to be refused, got {other:?}"),
    }
    assert_eq!(data_files(&b.root), files, "nothing was applied here");
    assert_eq!(
        server.file(REMOTE_PATH).expect("the cloud file"),
        replaced,
        "the cloud file was not overwritten either"
    );
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
}

#[test]
fn an_old_settings_file_with_password_sync_off_still_syncs_the_vault() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("old-switch-a", Platform::Linux);
    let b = Machine::new("old-switch-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
        // What an older build wrote with the switch off.
        std::fs::write(
            machine.root.join(crate::CONFIG_FILE_NAME),
            format!(
                r#"{{"version":1,"url":"{}","username":"{USER}","remote_dir":"Shellune","auto":true,"sync_secrets":false}}"#,
                server.url()
            ),
        )
        .expect("written");
        assert!(machine.service.load_config().expect("reads").is_some());
    }
    let mut web_id = None;
    a.edit(|state| web_id = Some(add_password_host(state, "web")));
    let web_id = web_id.expect("web");
    remember_in_vault(&a, web_id, HOST_PASSWORD, "device-a");
    expect_uploaded(a.service.sync());
    assert!(remote_text(&server).contains("\"vault\""));
    expect_pulled(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
}

// ---------------------------------------------------------------------------
// The encrypted vault on sync (R5, R6, R8)
// ---------------------------------------------------------------------------

/// The secret inside the vault records, so the tests can tell travel from loss.
const VAULT_SECRET: &str = "vault-secret-correct-battery";
/// A changed secret, for edit scenarios.
const VAULT_SECRET_2: &str = "vault-secret-changed-staple";
/// A second changed secret, from the other machine.
const VAULT_SECRET_3: &str = "vault-secret-late-copper";

fn cheap_kdf() -> KdfParams {
    KdfParams::new(64, 1, 1).expect("cheap parameters")
}

/// The whole connection book of a state: the SSH hosts and the desktop and
/// serial connections beside them, which a vault's reference mirror is the
/// mirror of.
fn connection_book_of(state: &LocalState) -> Vec<ConnectionRecord> {
    state.hosts.records()
}

fn vault_store(machine: &Machine) -> VaultStore {
    VaultStore::at(&machine.root)
}

fn open_vault(machine: &Machine) -> VaultContent {
    vault_store(machine)
        .open(&UnsealSource::LocalMachine, &*machine.secrets)
        .expect("this machine's vault opens")
}

fn save_vault(machine: &Machine, content: &VaultContent) {
    let records = connection_book_of(&machine.load());
    let mut content = content.clone();
    // The vault's reference mirror is a function of the whole connection book;
    // the editing service keeps the two together, and so does this helper.
    content.set_references(&shellune_storage::HostReference::snapshot_records(&records));
    vault_store(machine)
        .save_records(
            &content,
            &records,
            &[UnsealSource::LocalMachine],
            cheap_kdf(),
            &*machine.secrets,
        )
        .expect("the vault saves");
}

fn create_vault(machine: &Machine, edit: impl FnOnce(&mut VaultContent)) {
    let mut content = VaultContent::new();
    edit(&mut content);
    save_vault(machine, &content);
}

/// Replaces one credential record with a changed version — a new secret or a
/// new version — the way a future editing service will: the body has no
/// in-place update, so the content is rebuilt around the change.
fn replace_credential(
    machine: &Machine,
    id: CredentialId,
    change: impl FnOnce(VaultCredentialRecord) -> VaultCredentialRecord,
) {
    let mut change = Some(change);
    let content = open_vault(machine);
    let mut rebuilt = VaultContent::new();
    for key in content.keys().cloned() {
        rebuilt.insert_key(key).expect("the key returns");
    }
    for record in content.credentials().cloned() {
        if record.meta().id() == id {
            rebuilt
                .insert_credential(change.take().expect("one record")(record))
                .expect("replaces");
        } else {
            rebuilt.insert_credential(record).expect("returns");
        }
    }
    rebuilt.set_references(content.references());
    rebuilt.set_trust(content.trust().clone());
    save_vault(machine, &rebuilt);
}

/// The same credential record with another version, keeping name and user.
fn credential_at(
    record: &VaultCredentialRecord,
    counter: u64,
    device: &str,
    secret: &str,
) -> VaultCredentialRecord {
    let meta = record.meta();
    VaultCredentialRecord::new(
        CredentialMeta::new(
            meta.id(),
            meta.name().to_owned(),
            meta.user().map(str::to_owned),
            VaultRecordVersion::new(counter, device),
        ),
        SecretString::new(secret),
    )
}

fn credential_named(
    id: CredentialId,
    name: &str,
    counter: u64,
    secret: &str,
) -> VaultCredentialRecord {
    VaultCredentialRecord::new(
        CredentialMeta::new(
            id,
            name,
            Some("deploy".to_owned()),
            VaultRecordVersion::new(counter, "device-a"),
        ),
        SecretString::new(secret),
    )
}

fn secret_of(content: &VaultContent, id: CredentialId) -> Option<String> {
    content
        .credential(id)
        .and_then(|record| record.secret())
        .map(|secret| secret.expose().to_owned())
}

fn add_host_with_credential(
    state: &mut LocalState,
    name: &str,
    credential: CredentialId,
) -> HostId {
    let mut host = HostConfig::new(name, "10.0.0.9", 22, "deploy").expect("host");
    host.set_auth(Some(AuthMethodKind::Password));
    host.set_credential_id(Some(credential));
    let id = host.id();
    state.hosts.insert(host).expect("inserted");
    id
}

/// Adds a saved RDP connection that signs in with a shared credential of the
/// vault, the way the desktop form's picker binds one.
fn add_rdp_with_credential(state: &mut LocalState, name: &str, credential: CredentialId) -> HostId {
    let mut config = RdpConfig::new(name, "10.0.0.9", Some("desk")).expect("a valid record");
    config.set_credential_id(Some(credential));
    let id = config.id();
    state
        .hosts
        .insert_connection(ConnectionRecord::Rdp(config))
        .expect("inserted");
    id
}

/// Points the machine at an account with no password, leaving no WebDAV
/// password in its store: the sync passphrase is the only secret left.
fn connect_passwordless(machine: &Machine, server: &WebDavServer) {
    machine
        .service
        .save_config(&SyncConfig::new(server.url(), USER))
        .expect("settings saved");
}

/// Adds an SSH host that signs in with a password this machine remembers.
fn add_password_host(state: &mut LocalState, name: &str) -> HostId {
    let mut host = HostConfig::new(name, "10.0.0.5", 22, "deploy").expect("host");
    host.set_auth(Some(AuthMethodKind::Password));
    host.set_remember_secret(true);
    let id = host.id();
    state.hosts.insert(host).expect("inserted");
    id
}

/// Remembers `password` for `host` in the machine's vault, the way the
/// application saves a host form: a new vault when the machine has none.
fn remember_in_vault(machine: &Machine, host: HostId, password: &str, device: &str) {
    let mut content = if vault_store(machine).exists() {
        open_vault(machine)
    } else {
        VaultContent::new()
    };
    content.set_host_secret(host, SecretString::new(password), device);
    save_vault(machine, &content);
}

/// The host's password in the machine's vault; `None` without a vault.
fn vault_password(machine: &Machine, host: HostId) -> Option<String> {
    vault_store(machine)
        .exists()
        .then(|| open_vault(machine))
        .and_then(|content| {
            content
                .host_secret(host)
                .map(|secret| secret.expose().to_owned())
        })
}

/// Every call the machine's credential store answered for a `host-<uuid>`
/// entry.
fn host_entry_accesses(machine: &Machine) -> Vec<SecretAccess> {
    machine
        .secrets
        .accesses()
        .into_iter()
        .filter(SecretAccess::is_host_entry)
        .collect()
}

/// Two machines, both with the vault travelling, that synced `baseline`.
fn synced_vault_pair(
    name: &str,
    server: &WebDavServer,
    baseline: impl FnOnce(&mut VaultContent),
) -> (Machine, Machine) {
    let a = Machine::new(&format!("{name}-a"), Platform::Linux);
    let b = Machine::new(&format!("{name}-b"), Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(server);
    }
    create_vault(&a, baseline);
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    (a, b)
}

#[track_caller]
fn expect_vault_conflict(
    outcome: Result<SyncOutcome, SyncError>,
    count: usize,
) -> Vec<VaultConflict> {
    match outcome {
        Ok(SyncOutcome::Conflict(report)) => {
            assert_eq!(
                report.vault.len(),
                count,
                "the conflicts: {:?}",
                report.vault
            );
            report.vault
        }
        other => panic!("expected {count} vault conflicts, got {other:?}"),
    }
}

fn choice_for_record(id: CredentialId, side: VaultChoiceSide) -> VaultChoice {
    VaultChoice {
        key: VaultChoiceKey::Record {
            kind: VaultRecordKind::Credential,
            id: id.to_string(),
        },
        side,
    }
}

#[test]
fn the_vault_travels_sealed_under_the_webdav_password() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("vault-travel-a", Platform::Windows);
    let b = Machine::new("vault-travel-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let credential = CredentialId::new();
    a.edit(|state| {
        add_host_with_credential(state, "web", credential);
    });
    create_vault(&a, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // No sync passphrase is set anywhere: the WebDAV password is the unseal
    // secret (R5), and nothing else is asked for.
    assert!(a.service.passphrase().expect("read").is_none());
    expect_uploaded(a.service.sync());
    let text = remote_text(&server);
    assert!(text.contains("\"vault\""), "{text}");
    assert!(!text.contains(VAULT_SECRET), "{text}");
    assert!(!text.contains(DAV_PASSWORD), "{text}");
    assert_eq!(remote_document(&server).version(), 2);

    // A second machine with the same account and password restores the vault,
    // rebound to the same records, and is told what version it landed on.
    let pulled = expect_pulled(b.service.sync());
    let restored = pulled.vault_restored.expect("the vault travelled");
    assert!(restored.first_sync, "a first adoption says so");
    assert_eq!(restored.live_records, 1);
    assert!(restored.global_counter >= 1);
    let vault = open_vault(&b);
    assert_eq!(secret_of(&vault, credential).as_deref(), Some(VAULT_SECRET));
    let state = b.load();
    let web = state
        .hosts
        .records()
        .iter()
        .find_map(|record| match record {
            ConnectionRecord::Ssh(host) if host.name() == "web" => Some(host.clone()),
            _ => None,
        })
        .expect("the host arrived");
    assert_eq!(web.credential_id(), Some(credential));
    assert_eq!(
        vault.references(),
        &shellune_storage::HostReference::snapshot_records(&connection_book_of(&state))
    );
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());
    assert!(a.service.state().vault.is_some());
    assert!(b.service.state().vault.is_some());
    // The vault file holds no plaintext secret either.
    let vault_text =
        std::fs::read_to_string(b.root.join(shellune_storage::VAULT_FILE_NAME)).expect("read");
    assert!(!vault_text.contains(VAULT_SECRET), "{vault_text}");
}

#[test]
fn a_sync_keeps_the_desktop_references_in_the_vault_mirror() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("vault-desktop-a", Platform::Windows);
    let b = Machine::new("vault-desktop-b", Platform::Linux);
    for machine in [&a, &b] {
        machine.connect(&server);
    }
    let credential = CredentialId::new();
    let mut rdp = None;
    let mut vnc = None;
    a.edit(|state| {
        add_host_with_credential(state, "web", credential);
        rdp = Some(add_rdp_with_credential(state, "office", credential));
        let mut config = VncConfig::new("wall", "10.0.0.7").expect("a valid record");
        config.set_credential_id(Some(credential));
        vnc = Some(config.id());
        state
            .hosts
            .insert_connection(ConnectionRecord::Vnc(config))
            .expect("inserted");
    });
    let (rdp, vnc) = (
        rdp.expect("the RDP connection was added"),
        vnc.expect("the VNC connection was added"),
    );
    create_vault(&a, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // The upload re-seals the vault against the whole connection book: the
    // mirror it writes names the desktop connections too, not only the SSH
    // host, so no local save is needed to rebuild what the sync wrote.
    expect_uploaded(a.service.sync());
    let uploaded = open_vault(&a);
    assert_eq!(
        uploaded.references().len(),
        3,
        "one SSH host and two desktop connections: {:?}",
        uploaded.references()
    );
    for desktop in [rdp, vnc] {
        assert!(
            uploaded
                .references()
                .iter()
                .any(|reference| reference.host() == desktop
                    && reference.credential_id() == Some(credential)),
            "the desktop binding is in the mirror the sync wrote"
        );
    }

    // The machine that pulled writes the same mirror: every reference arrives
    // with the vault instead of waiting for a local edit to restore them.
    let pulled = expect_pulled(b.service.sync());
    assert!(pulled.vault_restored.is_some(), "the vault travelled");
    let vault = open_vault(&b);
    let state = b.load();
    assert_eq!(
        vault.references(),
        &shellune_storage::HostReference::snapshot_records(&connection_book_of(&state))
    );
    for desktop in [rdp, vnc] {
        assert!(
            vault
                .references()
                .iter()
                .any(|reference| reference.host() == desktop
                    && reference.credential_id() == Some(credential)),
            "the pulled vault names the desktop connection as well"
        );
    }
}

#[test]
fn a_passwordless_webdav_requires_a_sync_passphrase_before_the_vault_travels() {
    let server = WebDavServer::start(USER, "");
    let a = Machine::new("passphrase-a", Platform::Linux);
    connect_passwordless(&a, &server);
    let credential = CredentialId::new();
    a.edit(|state| {
        add_host_with_credential(state, "web", credential);
    });
    create_vault(&a, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // Without a passphrase nothing leaves the machine (R5).
    assert_eq!(a.service.sync().unwrap_err(), SyncError::PassphraseMissing);
    assert!(server.files().is_empty(), "{:?}", server.files());

    // With one, the vault travels sealed under it alone.
    a.service
        .set_passphrase(Some(&SecretString::new(PASSPHRASE)))
        .expect("saved");
    expect_uploaded(a.service.sync());
    let text = remote_text(&server);
    assert!(text.contains("\"vault\""), "{text}");
    assert!(!text.contains(PASSPHRASE), "{text}");

    // A new device with the same passphrase restores everything.
    let b = Machine::new("passphrase-b", Platform::Linux);
    connect_passwordless(&b, &server);
    b.service
        .set_passphrase(Some(&SecretString::new(PASSPHRASE)))
        .expect("saved");
    expect_pulled(b.service.sync());
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some(VAULT_SECRET)
    );

    // A wrong passphrase adopts nothing and overwrites nothing.
    let c = Machine::new("passphrase-c", Platform::Linux);
    connect_passwordless(&c, &server);
    c.service
        .set_passphrase(Some(&SecretString::new("not the passphrase")))
        .expect("saved");
    let before = server.file(REMOTE_PATH).expect("the cloud file");
    assert!(matches!(
        c.service.sync().unwrap_err(),
        SyncError::Vault(VaultStoreError::Sealed)
    ));
    assert!(!vault_store(&c).exists(), "no empty vault was written here");
    assert_eq!(server.file(REMOTE_PATH).expect("the cloud file"), before);
}

#[test]
fn changes_to_different_records_merge_and_one_record_changed_on_both_sides_conflicts() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let first = CredentialId::new();
    let second = CredentialId::new();
    let (a, b) = synced_vault_pair("merge-vault", &server, |content| {
        content
            .insert_credential(credential_named(first, "First login", 1, VAULT_SECRET))
            .expect("inserts");
        content
            .insert_credential(credential_named(second, "Second login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // Different records changed on both sides: both changes survive (R6).
    replace_credential(&a, first, |record| {
        credential_at(&record, 2, "device-a", VAULT_SECRET_2)
    });
    expect_uploaded(a.service.sync());
    replace_credential(&b, second, |record| {
        credential_at(&record, 2, "device-b", VAULT_SECRET_3)
    });
    expect_merged(b.service.sync());
    assert_eq!(
        secret_of(&open_vault(&b), first).as_deref(),
        Some(VAULT_SECRET_2)
    );
    assert_eq!(
        secret_of(&open_vault(&b), second).as_deref(),
        Some(VAULT_SECRET_3)
    );
    expect_pulled(a.service.sync());
    assert_eq!(
        secret_of(&open_vault(&a), first).as_deref(),
        Some(VAULT_SECRET_2)
    );
    assert_eq!(
        secret_of(&open_vault(&a), second).as_deref(),
        Some(VAULT_SECRET_3)
    );
    expect_up_to_date(a.service.sync());
    expect_up_to_date(b.service.sync());

    // The same record changed on both sides: a conflict with both sides
    // described, never a quiet last-write-wins.
    replace_credential(&a, first, |record| {
        credential_at(&record, 9, "device-a", "the-a-edit")
    });
    expect_uploaded(a.service.sync());
    replace_credential(&b, first, |record| {
        credential_at(&record, 9, "device-b", "the-b-edit")
    });
    let conflicts = expect_vault_conflict(b.service.sync(), 1);
    match &conflicts[0] {
        VaultConflict::Record {
            kind: VaultRecordKind::Credential,
            id,
            name,
            local,
            remote,
        } => {
            assert_eq!(*id, first.to_string());
            assert_eq!(name, "First login");
            assert_eq!(local.device_id, "device-b");
            assert_eq!(local.counter, 9);
            // The cloud's version was stamped by the merging device (the
            // global counter of the write), above the edit it carried.
            assert!(remote.counter >= 9, "{:?}", remote);
            assert_ne!(remote.device_id, local.device_id);
            assert!(!local.deleted && !remote.deleted);
        }
        other => panic!("a record conflict, got {other:?}"),
    }
    assert_eq!(
        secret_of(&open_vault(&b), first).as_deref(),
        Some("the-b-edit"),
        "nothing was applied while the conflict stands"
    );
    assert_eq!(
        secret_of(&open_vault(&a), first).as_deref(),
        Some("the-a-edit")
    );

    // Cancelling keeps the conflict and both sides.
    expect_vault_conflict(b.service.resolve_vault(&[]), 1);
    assert_eq!(
        secret_of(&open_vault(&b), first).as_deref(),
        Some("the-b-edit")
    );

    // A choice settles it; the chosen record applies to both sides. The cloud
    // already held it, so applying it here is the whole of the write.
    expect_pulled(
        b.service
            .resolve_vault(&[choice_for_record(first, VaultChoiceSide::Remote)]),
    );
    assert_eq!(
        secret_of(&open_vault(&b), first).as_deref(),
        Some("the-a-edit")
    );
    expect_up_to_date(b.service.sync());
    expect_up_to_date(a.service.sync());
    assert_eq!(
        secret_of(&open_vault(&a), first).as_deref(),
        Some("the-a-edit")
    );
}

#[test]
fn deleting_here_against_changing_there_is_a_conflict_not_a_resurrection() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (a, b) = synced_vault_pair("vault-delete", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // A deletes, B edits the same record.
    let mut deleted = open_vault(&a);
    assert!(deleted.remove_credential(credential).expect("tombstone"));
    save_vault(&a, &deleted);
    expect_uploaded(a.service.sync());
    replace_credential(&b, credential, |record| {
        credential_at(&record, 4, "device-b", "the-b-edit")
    });

    let conflicts = expect_vault_conflict(b.service.sync(), 1);
    match &conflicts[0] {
        VaultConflict::Record { local, remote, .. } => {
            assert!(!local.deleted, "this side changed the record");
            assert!(remote.deleted, "the other side deleted it");
        }
        other => panic!("a record conflict, got {other:?}"),
    }
    // The record is neither silently deleted nor silently resurrected.
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some("the-b-edit")
    );

    // The user keeps the change: the record lives on both sides.
    expect_merged(
        b.service
            .resolve_vault(&[choice_for_record(credential, VaultChoiceSide::Local)]),
    );
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some("the-b-edit")
    );
    expect_pulled(a.service.sync());
    assert_eq!(
        secret_of(&open_vault(&a), credential).as_deref(),
        Some("the-b-edit")
    );

    // A later deletion by one side travels to the other as a fact (R8: a
    // revoked trust or a deleted record reaches the other side).
    let mut deleted_again = open_vault(&a);
    assert!(
        deleted_again
            .remove_credential(credential)
            .expect("tombstone")
    );
    save_vault(&a, &deleted_again);
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    let vault = open_vault(&b);
    let record = vault.credential(credential).expect("the tombstone");
    assert!(
        record.meta().deleted().is_some(),
        "deleted, not resurrected"
    );
    assert!(record.secret().is_none());
}

#[test]
fn a_conflicted_vault_is_applied_all_at_once_or_not_at_all() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let first = CredentialId::new();
    let second = CredentialId::new();
    let (a, b) = synced_vault_pair("vault-atomic", &server, |content| {
        content
            .insert_credential(credential_named(first, "First login", 1, VAULT_SECRET))
            .expect("inserts");
        content
            .insert_credential(credential_named(second, "Second login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // A conflict exists, and a mergeable record waits behind it.
    replace_credential(&a, first, |record| {
        credential_at(&record, 2, "device-a", "the-a-edit")
    });
    expect_uploaded(a.service.sync());
    replace_credential(&b, first, |record| {
        credential_at(&record, 2, "device-b", "the-b-edit")
    });
    replace_credential(&b, second, |record| {
        credential_at(&record, 5, "device-b", "the-b-second")
    });
    let files = data_files(&b.root);
    let remote_before = server.file(REMOTE_PATH).expect("the cloud file");
    expect_vault_conflict(b.service.sync(), 1);
    assert_eq!(
        data_files(&b.root),
        files,
        "no part of the vault was applied while the conflict stands"
    );
    assert_eq!(
        server.file(REMOTE_PATH).expect("the cloud file"),
        remote_before
    );

    // A refused upload during the resolution changes nothing either.
    server.set_read_only(true);
    assert!(
        b.service
            .resolve_vault(&[choice_for_record(first, VaultChoiceSide::Local)])
            .is_err()
    );
    assert_eq!(data_files(&b.root), files);
    server.set_read_only(false);

    // Once decided, everything applies together.
    expect_merged(
        b.service
            .resolve_vault(&[choice_for_record(first, VaultChoiceSide::Local)]),
    );
    assert_eq!(
        secret_of(&open_vault(&b), first).as_deref(),
        Some("the-b-edit")
    );
    assert_eq!(
        secret_of(&open_vault(&b), second).as_deref(),
        Some("the-b-second")
    );
    expect_pulled(a.service.sync());
    assert_eq!(
        secret_of(&open_vault(&a), second).as_deref(),
        Some("the-b-second")
    );
}

#[test]
fn an_abnormally_rolled_back_cloud_vault_stops_automatic_sync() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (a, b) = synced_vault_pair("vault-rollback", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });
    // An older but once-valid cloud file, kept aside.
    let older = server.file(REMOTE_PATH).expect("the first upload");

    replace_credential(&a, credential, |record| {
        credential_at(&record, 2, "device-a", VAULT_SECRET_2)
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some(VAULT_SECRET_2)
    );

    // The cloud is replaced by the older ciphertext: an abnormal rollback
    // (R6). The machine has a baseline and refuses to apply or overwrite.
    server.put_file(REMOTE_PATH, &older);
    let files = data_files(&b.root);
    assert!(matches!(
        b.service.sync().unwrap_err(),
        SyncError::Rollback { .. }
    ));
    assert!(matches!(
        b.service.pull().unwrap_err(),
        SyncError::Rollback { .. }
    ));
    assert_eq!(data_files(&b.root), files, "nothing was rolled back here");
    assert_eq!(server.file(REMOTE_PATH).expect("the cloud file"), older);

    // The user may still choose this machine's data explicitly.
    expect_uploaded(b.service.resolve(Resolution::UseLocal));
    expect_pulled(a.service.sync());
    assert_eq!(
        secret_of(&open_vault(&a), credential).as_deref(),
        Some(VAULT_SECRET_2)
    );
    expect_up_to_date(b.service.sync());
}

#[test]
fn trust_travels_in_ciphertext_and_changed_identities_conflict_with_full_fingerprints() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let old_key = identity_key(1);
    let new_key_on_a = identity_key(2);
    let new_key_on_b = identity_key(3);
    let trust_with = |key: &shellune_storage::HostKey| {
        let mut trust = shellune_storage::HostTrust::new();
        trust
            .accept("web.example", 22, key, 1_700_000_000)
            .expect("accepted");
        trust
    };
    let (a, b) = synced_vault_pair("vault-trust", &server, |content| {
        content.set_trust(trust_with(&old_key));
    });

    // The same identity needs no second asking on the other machine (R8).
    assert_eq!(
        open_vault(&b)
            .trust()
            .entry("web.example", 22)
            .map(|e| e.fingerprint()),
        Some(old_key.fingerprint.as_str())
    );

    // Both sides accept different identities for the same server.
    let mut a_vault = open_vault(&a);
    a_vault.set_trust(trust_with(&new_key_on_a));
    save_vault(&a, &a_vault);
    expect_uploaded(a.service.sync());
    let mut b_vault = open_vault(&b);
    b_vault.set_trust(trust_with(&new_key_on_b));
    save_vault(&b, &b_vault);

    let conflicts = expect_vault_conflict(b.service.sync(), 1);
    match &conflicts[0] {
        VaultConflict::Trust {
            host,
            port,
            algorithm,
            local,
            remote,
            remote_source_platform,
            ..
        } => {
            assert_eq!(
                (host.as_str(), *port, algorithm.as_str()),
                ("web.example", 22, "ssh-ed25519")
            );
            assert_eq!(
                local.as_ref().map(|identity| identity.fingerprint.as_str()),
                Some(new_key_on_b.fingerprint.as_str()),
                "both complete fingerprints are shown"
            );
            assert_eq!(
                remote
                    .as_ref()
                    .map(|identity| identity.fingerprint.as_str()),
                Some(new_key_on_a.fingerprint.as_str())
            );
            assert_eq!(*remote_source_platform, "linux");
        }
        other => panic!("a trust conflict, got {other:?}"),
    }
    // Neither identity was replaced while the conflict stands.
    assert_eq!(
        open_vault(&b)
            .trust()
            .entry("web.example", 22)
            .map(|e| e.fingerprint()),
        Some(new_key_on_b.fingerprint.as_str())
    );

    // Cancelling keeps both; a choice settles it without any retry overriding
    // the local trust.
    expect_vault_conflict(b.service.resolve_vault(&[]), 1);
    // The cloud already holds the chosen identity: applying it is enough.
    expect_pulled(b.service.resolve_vault(&[VaultChoice {
        key: VaultChoiceKey::Trust {
            host: "web.example".to_owned(),
            port: 22,
            algorithm: "ssh-ed25519".to_owned(),
        },
        side: VaultChoiceSide::Remote,
    }]));
    assert_eq!(
        open_vault(&b)
            .trust()
            .entry("web.example", 22)
            .map(|e| e.fingerprint()),
        Some(new_key_on_a.fingerprint.as_str())
    );
    expect_up_to_date(b.service.sync());
    // The cloud was never rewritten by the choice — it already held the
    // identity — so the other machine has nothing left to do.
    expect_up_to_date(a.service.sync());

    // A revocation against a change is the same conflict (R8).
    let mut revoked = open_vault(&b);
    let mut trust = revoked.trust().clone();
    assert!(trust.forget("web.example", 22), "the trust was there");
    revoked.set_trust(trust);
    save_vault(&b, &revoked);
    let mut changed = open_vault(&a);
    changed.set_trust(trust_with(&new_key_on_b));
    save_vault(&a, &changed);
    expect_uploaded(a.service.sync());
    let conflicts = expect_vault_conflict(b.service.sync(), 1);
    match &conflicts[0] {
        VaultConflict::Trust { local, remote, .. } => {
            assert!(local.is_none(), "this side revoked the trust");
            assert!(remote.is_some(), "the other side changed it");
        }
        other => panic!("a trust conflict, got {other:?}"),
    }
}

/// One presented identity, distinct by its seed.
fn identity_key(seed: u8) -> shellune_storage::HostKey {
    shellune_storage::HostKey::new(
        "ssh-ed25519",
        shellune_core::sha256_fingerprint(&[seed; 32]).expect("fingerprint"),
        format!("ssh-ed25519 AAAAidentity-{seed}"),
    )
    .expect("identity")
}

#[test]
fn a_tampered_cloud_vault_is_refused_whole_and_nothing_changes() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (_a, b) = synced_vault_pair("vault-tamper", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // The cloud's vault block is changed without knowing the secret: the
    // authentication tag must refuse it, whole (R8).
    let mut document: serde_json::Value =
        serde_json::from_slice(&server.file(REMOTE_PATH).expect("the cloud file")).expect("json");
    let ciphertext = document["vault"]["ciphertext"]
        .as_str()
        .expect("the sealed body")
        .to_owned();
    let mut bytes: Vec<u8> = ciphertext.into_bytes();
    // Replace the first character with a different base64 character, so the
    // body always changes (swapping two characters is a no-op when they are
    // equal, which a random ciphertext sometimes has).
    bytes[0] = if bytes[0] == b'A' { b'B' } else { b'A' };
    document["vault"]["ciphertext"] =
        serde_json::Value::String(String::from_utf8(bytes).expect("still base64 text"));
    let tampered = serde_json::to_vec(&document).expect("json");
    server.put_file(REMOTE_PATH, &tampered);

    let files = data_files(&b.root);
    assert!(matches!(b.service.sync().unwrap_err(), SyncError::Vault(_)));
    assert_eq!(data_files(&b.root), files, "nothing was applied here");
    assert_eq!(
        server.file(REMOTE_PATH).expect("the cloud file"),
        tampered,
        "the tampered file was not overwritten either"
    );
}

#[test]
fn an_empty_cloud_vault_never_overwrites_local_records() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (_a, b) = synced_vault_pair("vault-empty", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // The cloud is replaced by a valid, empty vault — an old client that
    // overwrote the file, or a rollback to before anything existed. A machine
    // with records and a baseline applies none of it and overwrites nothing.
    let cipher = VaultCipher::seal(
        &VaultContent::new(),
        None,
        &[KeySource::Passphrase {
            purpose: PassphrasePurpose::WebDavPassword,
            value: SecretString::new(DAV_PASSWORD),
        }],
        cheap_kdf(),
    )
    .expect("seals");
    let mut options = ExportOptions::new(Platform::Linux);
    options.kdf = cheap_kdf();
    let document = ShelluneData::export_from_vault(
        &LocalState::default(),
        &options.with_vault(cipher),
        None,
        None,
    )
    .expect("exports")
    .document;
    let empty = document.to_json().expect("json");
    server.put_file(REMOTE_PATH, &empty);

    let files = data_files(&b.root);
    assert!(matches!(
        b.service.sync().unwrap_err(),
        SyncError::Rollback { .. } | SyncError::Vault(_)
    ));
    assert_eq!(
        data_files(&b.root),
        files,
        "an empty remote vault is not a valid overwrite"
    );
    assert_eq!(server.file(REMOTE_PATH).expect("the cloud file"), empty);
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some(VAULT_SECRET),
        "the local records stand"
    );
}

/// Puts a version 1 document with a sealed password block into the cloud, as
/// an older build syncing passwords under `PASSPHRASE` wrote it: one host,
/// `web`, whose password is `HOST_PASSWORD`.
fn put_legacy_document(server: &WebDavServer) -> HostId {
    let mut state = LocalState::default();
    let web_id = add_password_host(&mut state, "web");
    let mut sealed = VaultContent::new();
    sealed.set_host_secret(web_id, SecretString::new(HOST_PASSWORD), "device-old");
    let mut options = ExportOptions::new(Platform::Linux);
    options.kdf = cheap_kdf();
    let document = ShelluneData::export_from_vault(
        &state,
        &options.with_passphrase(SecretString::new(PASSPHRASE)),
        Some(&sealed),
        None,
    )
    .expect("exports")
    .document;
    assert!(document.has_secrets());
    assert_eq!(document.version(), 1);
    server.put_file(REMOTE_PATH, &document.to_json().expect("json"));
    web_id
}

#[test]
fn a_version_1_password_block_moves_into_the_vault_and_the_cloud_becomes_version_2() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let web_id = put_legacy_document(&server);
    let legacy = server.file(REMOTE_PATH).expect("the cloud file");

    // Only the sync passphrase opens the block: without it, nothing is written
    // anywhere — the cloud keeps its passwords, and no vault is made here.
    let a = Machine::new("legacy-block-a", Platform::Linux);
    a.connect(&server);
    assert_eq!(a.service.sync().unwrap_err(), SyncError::PassphraseMissing);
    assert_eq!(server.file(REMOTE_PATH).expect("the cloud file"), legacy);
    assert!(!vault_store(&a).exists());
    assert!(a.host_names().is_empty());

    // With it, the block's password lands in a new vault here, the host
    // remembers it, and the cloud carries the vault instead of the block.
    a.service
        .set_passphrase(Some(&SecretString::new(PASSPHRASE)))
        .expect("saved");
    a.secrets.clear_accesses();
    a.service.sync().expect("synced");
    assert_eq!(vault_password(&a, web_id).as_deref(), Some(HOST_PASSWORD));
    assert!(
        a.load()
            .hosts
            .connection(web_id)
            .is_some_and(|record| record.remembers_secret())
    );
    let document = remote_document(&server);
    assert_eq!(document.version(), 2);
    assert!(document.has_vault());
    assert!(!document.has_secrets());
    let text = remote_text(&server);
    assert!(!text.contains(HOST_PASSWORD), "{text}");
    assert!(
        host_entry_accesses(&a).is_empty(),
        "{:?}",
        a.secrets.accesses()
    );
    assert!(a.secrets.is_empty(), "no host entry was written");
    expect_up_to_date(a.service.sync());

    // Another machine with the account's password — and no passphrase — now
    // gets the password from the vault.
    let b = Machine::new("legacy-block-b", Platform::Linux);
    b.connect(&server);
    expect_pulled(b.service.sync());
    assert_eq!(vault_password(&b, web_id).as_deref(), Some(HOST_PASSWORD));
}

#[test]
fn a_version_1_password_block_never_overrides_the_vaults_own_record() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let web_id = put_legacy_document(&server);

    // This machine already holds the same host with a newer password in its
    // vault: the block only fills what the vault never had.
    let a = Machine::new("legacy-kept-a", Platform::Linux);
    a.connect(&server);
    a.service
        .set_passphrase(Some(&SecretString::new(PASSPHRASE)))
        .expect("saved");
    let document = remote_document(&server);
    let state = LocalState {
        hosts: document.shared().hosts().clone(),
        ..LocalState::default()
    };
    a.save(&state);
    remember_in_vault(&a, web_id, "newer-password", "device-a");
    // Both sides hold data on a first sync: the user decides, and "use this
    // machine's data" still keeps nothing of the block that the vault has.
    expect_conflict(a.service.sync());
    assert!(
        remote_document(&server).has_secrets(),
        "nothing was written"
    );
    expect_uploaded(a.service.resolve(Resolution::UseLocal));
    assert_eq!(
        vault_password(&a, web_id).as_deref(),
        Some("newer-password")
    );
    let document = remote_document(&server);
    assert!(document.has_vault(), "the cloud carries the vault now");
    assert!(!document.has_secrets());
}

#[test]
fn without_entity_tags_a_write_made_meanwhile_is_merged_not_overwritten() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    server.set_etags(false);
    let (a, b) = synced_pair("no-tags-race", &server);
    b.edit(|state| {
        add_host(state, "b-host");
    });
    // A writes its own change; the cloud is then put back, and A's file
    // arrives again right after B's first read - between B's read and its
    // write, where a server without tags cannot refuse B's upload.
    let before = server.file(REMOTE_PATH).expect("remote");
    a.edit(|state| {
        add_host(state, "a-host");
    });
    expect_uploaded(a.service.sync());
    let from_a = server.file(REMOTE_PATH).expect("remote");
    server.put_file(REMOTE_PATH, &before);
    server.change_after_gets(1, &from_a);

    expect_merged(b.service.sync());
    let names: Vec<String> = remote_document(&server)
        .shared()
        .hosts()
        .records()
        .iter()
        .map(|record| record.name().to_owned())
        .collect();
    assert!(
        names.contains(&"a-host".to_owned()) && names.contains(&"b-host".to_owned()),
        "both machines' hosts are in the cloud: {names:?}"
    );
}

#[test]
fn a_base_that_does_not_match_the_last_sync_is_never_merged_against() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let (a, b) = synced_pair("stale-base", &server);
    // The base no longer describes the last sync (a damaged or foreign file).
    std::fs::write(b.root.join(crate::BASE_FILE_NAME), b"{ not a document").expect("written");
    a.edit(|state| readdress(state, "web", "10.7.0.1"));
    expect_uploaded(a.service.sync());
    b.edit(|state| readdress(state, "db", "10.7.0.2"));
    let report = expect_conflict(b.service.sync());
    assert!(
        !report.per_record,
        "without a trusted base only a whole side can be kept"
    );
}

#[test]
fn a_machine_behind_choosing_its_own_data_never_rolls_the_others_back() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (a, b) = synced_vault_pair("vault-use-local-floor", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });
    // A moves the vault on twice; B does not hear of it.
    replace_credential(&a, credential, |record| {
        credential_at(&record, 2, "device-a", VAULT_SECRET_2)
    });
    expect_uploaded(a.service.sync());
    replace_credential(&a, credential, |record| {
        credential_at(&record, 3, "device-a", "third-secret")
    });
    expect_uploaded(a.service.sync());

    // B keeps its own data over the cloud: what it writes must land above
    // every version A already applied, or A refuses it as a rollback forever.
    expect_uploaded(b.service.resolve(Resolution::UseLocal));
    let outcome = a.service.sync();
    assert!(
        !matches!(outcome, Err(SyncError::Rollback { .. })),
        "A takes B's choice instead of refusing it: {outcome:?}"
    );
    outcome.expect("A syncs");
    assert_eq!(
        secret_of(&open_vault(&a), credential).as_deref(),
        Some(VAULT_SECRET),
        "the data B chose to keep reached A"
    );
}

#[test]
fn a_rolled_back_cloud_is_repaired_by_merging_both_vaults() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let credential = CredentialId::new();
    let (a, b) = synced_vault_pair("vault-rollback-repair", &server, |content| {
        content
            .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });
    let older = server.file(REMOTE_PATH).expect("the first upload");
    replace_credential(&a, credential, |record| {
        credential_at(&record, 2, "device-a", VAULT_SECRET_2)
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());
    server.put_file(REMOTE_PATH, &older);
    assert!(matches!(
        b.service.sync().unwrap_err(),
        SyncError::Rollback { .. }
    ));

    // The repair merges record by record: B's newer copy of the record wins
    // over the stale one, and the result lands above both versions.
    b.service.repair_rollback().expect("the repair syncs");
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some(VAULT_SECRET_2)
    );
    expect_up_to_date(b.service.sync());
    let outcome = a.service.sync();
    assert!(
        !matches!(outcome, Err(SyncError::Rollback { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        secret_of(&open_vault(&a), credential).as_deref(),
        Some(VAULT_SECRET_2)
    );
}

#[test]
fn separate_vault_passphrase_wraps_v2_vault_without_webdav_password_and_refuses_when_missing() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("sep-pass-a", Platform::Linux);
    a.connect(&server);
    let credential = CredentialId::new();
    let mut vault = VaultContent::new();
    vault
        .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
        .expect("inserts");
    VaultStore::at(&a.root)
        .save(
            &vault,
            &[],
            &[UnsealSource::LocalMachine],
            cheap_kdf(),
            &*a.secrets,
        )
        .expect("saved local vault");

    // Enabling separate_vault_passphrase without saving SyncPassphrase must fail
    // explicitly and NEVER silently fall back to the WebDAV password.
    a.update_config(|config| config.separate_vault_passphrase = true);
    assert_eq!(
        a.service.sync().unwrap_err(),
        SyncError::PassphraseMissing,
        "missing separate sync passphrase must not fall back to WebDAV password"
    );
    assert!(
        server.file(REMOTE_PATH).is_none(),
        "nothing is uploaded when separate passphrase is missing"
    );

    // Once SyncPassphrase is set, sync uploads a v2 document whose vault is
    // wrapped ONLY with SyncPassphrase (not WebDavPassword).
    let separate = SecretString::new("separate-zero-knowledge-passphrase");
    a.service
        .set_passphrase(Some(&separate))
        .expect("saved passphrase");
    expect_uploaded(a.service.sync());

    let remote_bytes = server.file(REMOTE_PATH).expect("uploaded remote file");
    let remote_doc = ShelluneData::from_json(&remote_bytes).expect("valid v2 document");
    assert_eq!(
        remote_doc.version(),
        2,
        "sync stays on compatible v2 format"
    );
    let remote_cipher = remote_doc.vault().expect("v2 document carries vault");
    assert!(
        matches!(
            remote_cipher.open(&shellune_storage::KeySource::Passphrase {
                purpose: shellune_storage::PassphrasePurpose::WebDavPassword,
                value: SecretString::new(DAV_PASSWORD),
            }),
            Err(VaultStoreError::Sealed)
        ),
        "WebDAV server password must NOT decrypt a vault sealed with a separate sync passphrase"
    );
    let opened = remote_cipher
        .open(&shellune_storage::KeySource::Passphrase {
            purpose: shellune_storage::PassphrasePurpose::SyncPassphrase,
            value: separate.clone(),
        })
        .expect("separate sync passphrase opens the v2 vault");
    assert_eq!(
        secret_of(&opened, credential).as_deref(),
        Some(VAULT_SECRET)
    );

    // Machine B without separate passphrase mode (using only WebDAV password)
    // fails cleanly with Vault(Sealed) without corrupting local state.
    let b = Machine::new("sep-pass-b", Platform::Windows);
    b.connect(&server);
    let b_before = data_files(&b.root);
    assert_eq!(
        b.service.sync().unwrap_err(),
        SyncError::Vault(VaultStoreError::Sealed)
    );
    assert_eq!(data_files(&b.root), b_before);

    // Enabling separate passphrase mode on B with the matching passphrase pulls cleanly.
    b.update_config(|config| config.separate_vault_passphrase = true);
    b.service
        .set_passphrase(Some(&separate))
        .expect("saved passphrase on B");
    expect_pulled(b.service.sync());
    assert_eq!(
        secret_of(&open_vault(&b), credential).as_deref(),
        Some(VAULT_SECRET)
    );
}

#[test]
fn non_loopback_http_is_refused_until_explicitly_confirmed() {
    let dir = scratch("insecure-http");
    let store = crate::SyncConfigStore::at(&dir);
    let secrets = Arc::new(MemorySecrets::new());
    let service = SyncService::new(LocalData::at(&dir), Platform::Linux, secrets);

    // Non-loopback http:// is rejected on save and test_connection until confirmed.
    let unconfirmed = SyncConfig::new("http://example.com/dav/", USER);
    assert!(matches!(
        store.save(&unconfirmed),
        Err(crate::ConfigError::InsecureHttpNotConfirmed { ref host }) if host == "example.com"
    ));
    assert!(matches!(
        SyncService::test_connection(&unconfirmed, None),
        Err(WebDavError::InsecureHttpNotConfirmed { ref host }) if host == "example.com"
    ));

    // A legacy sync.json written by an older build without allow_insecure_http
    // loads cleanly with allow_insecure_http = false, and sync() refuses it.
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        store.path(),
        r#"{"version":1,"url":"http://example.com/dav/","username":"me","remote_dir":"Shellune","auto":false}"#,
    )
    .expect("write legacy sync.json");
    let loaded = store.load().expect("loads").expect("present");
    assert!(!loaded.allow_insecure_http);
    assert!(!loaded.separate_vault_passphrase);
    assert!(matches!(
        service.sync(),
        Err(SyncError::Remote(WebDavError::InsecureHttpNotConfirmed { ref host }))
            if host == "example.com"
    ));

    // Loopback HTTP and HTTPS save cleanly without allow_insecure_http.
    for allowed_url in [
        "http://127.0.0.1:8080/dav/",
        "http://127.0.0.2:8080/dav/",
        "http://localhost:8080/dav/",
        "http://[::1]:8080/dav/",
        "https://example.com/dav/",
    ] {
        let cfg = SyncConfig::new(allowed_url, USER);
        store.save(&cfg).expect("loopback or https saves cleanly");
    }

    // Explicit confirmation allows saving non-loopback http:// and persists across reloads.
    let mut confirmed = unconfirmed;
    confirmed.allow_insecure_http = true;
    store.save(&confirmed).expect("confirmed http saves");
    assert_eq!(store.load().expect("reloads"), Some(confirmed));

    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn sync_files_enforce_private_unix_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("unix-sync-perms", Platform::Linux);
    a.connect(&server);
    let mut state = a.service.data().load().expect("loads");
    add_host(&mut state, "web");
    a.save(&state);
    expect_uploaded(a.service.sync());

    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&a.root), 0o700, "data directory must be 0o700");
    assert_eq!(
        mode(&a.root.join(crate::CONFIG_FILE_NAME)),
        0o600,
        "sync.json must be 0o600"
    );
    assert_eq!(
        mode(&a.root.join(crate::STATE_FILE_NAME)),
        0o600,
        "sync-state.json must be 0o600"
    );
    assert_eq!(
        mode(&a.root.join(crate::BASE_FILE_NAME)),
        0o600,
        "sync-base.json must be 0o600"
    );
}

#[test]
fn webdav_v2_syncs_notes_ai_providers_and_vault_v4_api_keys_while_excluding_device_local_state() {
    use shellune_core::{AiProtocol, NoteScope};
    use shellune_storage::{
        AiHistoryBook, AiHistoryMessage, AiHistoryStore, ConflictSection, McpSettings,
        McpSettingsStore, MergeSide,
    };

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("notes-ai-a", Platform::Linux);
    let b = Machine::new("notes-ai-b", Platform::Macos);
    a.connect(&server);
    b.connect(&server);

    // Machine A creates a host, a note, an AI provider, and a Vault v4 API key,
    // plus device-local history, MCP settings, MCP token, and R1 toggles.
    let mut host_id = HostId::new();
    let mut note_a_id = shellune_core::NoteId::new();
    let mut provider_id = shellune_core::AiProviderId::new();
    a.edit(|state| {
        host_id = add_host(state, "prod-web");
        note_a_id = state
            .notes
            .create(
                "Deploy Checklist",
                ["deploy".to_owned()],
                NoteScope::Host { host_id },
                "```bash\nsystemctl status app\n```",
                100,
            )
            .expect("note");
        provider_id = state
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
        state
            .ai_providers
            .set_provider_models(provider_id, ["gpt-4.1-mini".to_owned()])
            .expect("models");
        state
            .ai_providers
            .set_provider_options(
                provider_id,
                Some(0.3),
                Some(4096),
                Some(shellune_core::AiReasoningEffort::Medium),
            )
            .expect("options");
        state
            .ai_providers
            .set_global_system_prompt(Some("Always check logs first.".to_owned()))
            .expect("global rule");
        state
            .ai_providers
            .set_host_system_prompt(host_id, "Prod web host rule")
            .expect("host rule");
        state
            .ai_providers
            .create_slash_template("check-web", "Check Web", "Inspect nginx status.")
            .expect("slash template");
        state
            .notes
            .create_template(
                "Web Triage",
                "Triage: {{host}}",
                ["ops".to_owned()],
                "## Logs\n",
            )
            .expect("note template");
        state.preferences.notes_enabled = Some(false);
        state.preferences.ai_enabled = Some(false);
        state.preferences.side_panel_width = Some(480.0);
        state.preferences.ai_send_on_enter = Some(true);
        state.preferences.notes_sort = Some("title".to_owned());
        state
            .notes
            .set_pinned(note_a_id, true, 105)
            .expect("pinned");
    });

    // Save Vault v4 with AI API key on machine A.
    let mut vault_a = VaultContent::new();
    vault_a.set_ai_secret(provider_id, SecretString::new("sk-openai-v1"), "device-a");
    VaultStore::at(&a.root)
        .save_records(
            &vault_a,
            &a.load().hosts.records(),
            &[UnsealSource::LocalMachine],
            KdfParams::new(64, 1, 1).expect("kdf"),
            &*a.secrets,
        )
        .expect("vault saved");

    // Device-local state on A that MUST NOT sync.
    let mut hist = AiHistoryBook::new();
    let thread_id = hist.create_thread("global", 100);
    hist.rename_thread(&thread_id, "Private Thread");
    hist.push_message_in_scope(
        &thread_id,
        Some("global".to_owned()),
        Some(provider_id),
        AiHistoryMessage::user("private-local-chat", 100).with_context_labels(["Host: prod-web"]),
    );
    AiHistoryStore::at(&a.root).save(&hist).expect("history");
    McpSettingsStore::at(&a.root)
        .save(&McpSettings::new(true, 41_234).with_approval_timeout_secs(Some(75)))
        .expect("mcp");
    let mut audit_a = shellune_storage::McpAuditLog::new();
    audit_a.push(shellune_storage::McpAuditRecord {
        id: "audit-sync-a".to_owned(),
        timestamp_unix: 105,
        caller: "LocalSyncClient".to_owned(),
        tool_name: "read_terminal_output".to_owned(),
        target_summary: Some("private-audit-target".to_owned()),
        outcome: shellune_storage::McpAuditRecordOutcome::ReadAllowed,
        duration_ms: 5,
        error_summary: None,
        high_risk: false,
    });
    shellune_storage::McpAuditStore::at(&a.root)
        .save(&audit_a)
        .expect("mcp audit");
    a.secrets
        .save_app(AppSecret::McpToken, &SecretString::new("mcp-local-token-a"))
        .expect("mcp token");

    // A uploads; verify remote payload excludes all device-local items & plaintext API key.
    expect_uploaded(a.service.sync());
    let remote_json = remote_text(&server);
    assert!(remote_json.contains("Deploy Checklist"), "{remote_json}");
    assert!(
        remote_json.contains("https://api.openai.com/v1/responses"),
        "{remote_json}"
    );
    assert!(
        !remote_json.contains("sk-openai-v1"),
        "API key encrypted in vault"
    );
    assert!(
        !remote_json.contains("private-local-chat"),
        "history excluded"
    );
    assert!(!remote_json.contains("41234"), "mcp port excluded");
    assert!(
        !remote_json.contains("private-audit-target"),
        "mcp audit excluded"
    );
    assert!(
        !remote_json.contains("LocalSyncClient"),
        "mcp audit caller excluded"
    );
    assert!(
        !remote_json.contains("mcp-local-token-a"),
        "mcp token excluded"
    );
    assert!(!remote_json.contains("notes_enabled"), "R1 toggle excluded");
    assert!(!remote_json.contains("ai_enabled"), "R1 toggle excluded");
    assert!(
        !remote_json.contains("side_panel_width"),
        "side_panel_width excluded"
    );
    assert!(
        !remote_json.contains("ai_send_on_enter"),
        "ai_send_on_enter excluded"
    );
    assert!(!remote_json.contains("notes_sort"), "notes_sort excluded");
    assert!(
        !remote_json.contains("Private Thread"),
        "thread title excluded"
    );
    assert!(remote_json.contains("\"pinned\": true"), "pinned syncs");

    // B sets its own local R1 toggles, UI prefs & MCP settings before pulling.
    b.edit(|state| {
        state.preferences.notes_enabled = Some(true);
        state.preferences.ai_enabled = Some(true);
        state.preferences.side_panel_width = Some(340.0);
        state.preferences.ai_send_on_enter = Some(false);
        state.preferences.notes_sort = Some("updated".to_owned());
    });
    McpSettingsStore::at(&b.root)
        .save(&McpSettings::new(false, 0))
        .expect("b mcp");

    // B pulls notes, AI provider metadata, and Vault v4 API key.
    let pulled = expect_pulled(b.service.sync());
    assert_eq!(pulled.notes.added, 1);
    assert_eq!(pulled.ai_providers.added, 1);
    let b_state = b.load();
    assert_eq!(
        b_state.notes.get(note_a_id).expect("note synced").title(),
        "Deploy Checklist"
    );
    assert!(b_state.notes.get(note_a_id).expect("note synced").pinned());
    assert_eq!(
        b_state
            .ai_providers
            .get(provider_id)
            .expect("provider synced")
            .protocol(),
        AiProtocol::OpenAiResponses
    );
    assert_eq!(
        b_state
            .ai_providers
            .get(provider_id)
            .expect("provider synced")
            .models(),
        &["gpt-4.1-mini"]
    );
    assert_eq!(
        b_state.ai_providers.global_system_prompt(),
        Some("Always check logs first.")
    );
    assert_eq!(
        b_state.ai_providers.host_system_prompt(host_id),
        Some("Prod web host rule")
    );
    assert_eq!(b_state.ai_providers.slash_templates().len(), 1);
    assert_eq!(b_state.notes.templates().len(), 1);
    assert_eq!(b_state.preferences.notes_enabled, Some(true));
    assert_eq!(b_state.preferences.ai_enabled, Some(true));
    assert_eq!(b_state.preferences.side_panel_width, Some(340.0));
    assert_eq!(b_state.preferences.ai_send_on_enter, Some(false));
    assert_eq!(b_state.preferences.notes_sort.as_deref(), Some("updated"));
    assert!(
        AiHistoryStore::at(&b.root)
            .load()
            .expect("loads")
            .is_empty()
    );
    assert!(!McpSettingsStore::at(&b.root).load().expect("loads").enabled);
    assert!(
        shellune_storage::McpAuditStore::at(&b.root)
            .load()
            .expect("loads")
            .is_empty()
    );
    assert!(
        b.secrets
            .load_app(AppSecret::McpToken)
            .expect("loads")
            .is_none()
    );
    let b_vault = VaultStore::at(&b.root)
        .open(&UnsealSource::LocalMachine, &*b.secrets)
        .expect("b vault opens");
    assert_eq!(
        b_vault.ai_secret(provider_id).map(SecretString::expose),
        Some("sk-openai-v1")
    );

    // Concurrent non-conflicting change: A deletes the last note while B adds a new note.
    a.edit(|state| {
        state.notes.remove(note_a_id);
    });
    expect_uploaded(a.service.sync());

    let mut note_b_id = shellune_core::NoteId::new();
    b.edit(|state| {
        note_b_id = state
            .notes
            .create("B Note", [], NoteScope::Global, "echo hi", 200)
            .expect("b note");
    });
    // Automatic sync merges B's addition with A's deletion of the last note cleanly!
    match b.service.sync().expect("syncs cleanly") {
        SyncOutcome::Merged(report) => {
            assert_eq!(report.state.notes.len(), 1);
            assert!(report.state.notes.get(note_a_id).is_none());
            assert!(report.state.notes.get(note_b_id).is_some());
        }
        other => panic!("expected clean auto-merge of notes, got {other:?}"),
    }
    expect_pulled(a.service.sync());
    assert_eq!(a.load().notes.len(), 1);
    assert!(a.load().notes.get(note_b_id).is_some());

    // Conflicting edits to the same note and the same AI API key surface structured conflicts.
    a.edit(|state| {
        state
            .notes
            .update(note_b_id, "Title A", [], NoteScope::Global, "echo hi", 300)
            .expect("update a");
    });
    let mut vault_a2 = VaultStore::at(&a.root)
        .open(&UnsealSource::LocalMachine, &*a.secrets)
        .expect("open a");
    vault_a2.set_ai_secret(provider_id, SecretString::new("sk-key-from-a"), "device-a");
    VaultStore::at(&a.root)
        .save_records(
            &vault_a2,
            &a.load().hosts.records(),
            &[UnsealSource::LocalMachine],
            KdfParams::new(64, 1, 1).expect("kdf"),
            &*a.secrets,
        )
        .expect("save a");
    expect_uploaded(a.service.sync());

    b.edit(|state| {
        state
            .notes
            .update(note_b_id, "Title B", [], NoteScope::Global, "echo hi", 301)
            .expect("update b");
    });
    let mut vault_b2 = VaultStore::at(&b.root)
        .open(&UnsealSource::LocalMachine, &*b.secrets)
        .expect("open b");
    vault_b2.set_ai_secret(provider_id, SecretString::new("sk-key-from-b"), "device-b");
    VaultStore::at(&b.root)
        .save_records(
            &vault_b2,
            &b.load().hosts.records(),
            &[UnsealSource::LocalMachine],
            KdfParams::new(64, 1, 1).expect("kdf"),
            &*b.secrets,
        )
        .expect("save b");

    let conflict = expect_conflict(b.service.sync());
    assert_eq!(conflict.vault.len(), 1);
    match &conflict.vault[0] {
        VaultConflict::Record { kind, id, name, .. } => {
            assert_eq!(*kind, VaultRecordKind::AiSecret);
            assert_eq!(id, &provider_id.to_string());
            assert_eq!(name, "OpenAI");
        }
        other => panic!("expected AiSecret vault conflict, got {other:?}"),
    }
    assert_eq!(conflict.document.len(), 1);
    assert_eq!(conflict.document[0].section, ConflictSection::Note);
    assert_eq!(conflict.document[0].field, "title");

    // Resolve both conflicts choosing B's note title and A's API key.
    let vault_choices = vec![VaultChoice {
        key: VaultChoiceKey::Record {
            kind: VaultRecordKind::AiSecret,
            id: provider_id.to_string(),
        },
        side: VaultChoiceSide::Remote,
    }];
    let doc_answers =
        std::collections::BTreeMap::from([(conflict.document[0].key.clone(), MergeSide::Local)]);
    match b
        .service
        .resolve_records(&vault_choices, &doc_answers)
        .expect("resolved")
    {
        SyncOutcome::Merged(report) => {
            let note = report.state.notes.get(note_b_id).expect("note");
            assert_eq!(note.title(), "Title B");
            assert_eq!(note.updated_unix(), 301);
        }
        other => panic!("expected merged resolution, got {other:?}"),
    }
    let resolved_vault = VaultStore::at(&b.root)
        .open(&UnsealSource::LocalMachine, &*b.secrets)
        .expect("b vault opens");
    assert_eq!(
        resolved_vault
            .ai_secret(provider_id)
            .map(SecretString::expose),
        Some("sk-key-from-a")
    );
}

#[test]
fn webdav_v2_resolves_concurrent_note_scope_rebind_and_ai_http_provider_conflicts() {
    use shellune_core::{AiProtocol, GroupPath, NoteScope};
    use shellune_storage::{ConflictSection, MergeSide};

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("scope-http-a", Platform::Linux);
    let b = Machine::new("scope-http-b", Platform::Macos);
    a.connect(&server);
    b.connect(&server);

    let mut host_id = HostId::new();
    let mut note_id = shellune_core::NoteId::new();
    let mut provider_id = shellune_core::AiProviderId::new();
    let prod = GroupPath::parse("Prod").expect("path");
    a.edit(|state| {
        host_id = add_host(state, "web");
        state.groups.insert(&prod).expect("group");
        note_id = state
            .notes
            .create("Ops", ["ops".to_owned()], NoteScope::Global, "body", 100)
            .expect("note");
        provider_id = state
            .ai_providers
            .create(
                "LAN LLM",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.1:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("provider");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // Machine A rebinds note Global -> Group("Prod") and updates confirmed non-loopback HTTP URL.
    a.edit(|state| {
        state
            .notes
            .rebind_scope(
                note_id,
                NoteScope::Group {
                    group_path: prod.clone(),
                },
                200,
            )
            .expect("rebound a");
        state
            .ai_providers
            .update(
                provider_id,
                "LAN LLM",
                AiProtocol::OpenAiCompatible,
                "http://10.0.0.2:8080/v1",
                "llama3",
                true,
                false,
            )
            .expect("updated a");
    });
    expect_uploaded(a.service.sync());

    // Machine B rebinds note Global -> Host(host_id) and switches provider to HTTPS.
    b.edit(|state| {
        state
            .notes
            .rebind_scope(note_id, NoteScope::Host { host_id }, 201)
            .expect("rebound b");
        state
            .ai_providers
            .update(
                provider_id,
                "LAN LLM",
                AiProtocol::OpenAiCompatible,
                "https://llm.example.com/v1",
                "llama3",
                false,
                false,
            )
            .expect("updated b");
    });

    let conflict = expect_conflict(b.service.sync());
    assert!(conflict.per_record);
    assert_eq!(conflict.document.len(), 2, "{:?}", conflict.document);
    let note_conflict = conflict
        .document
        .iter()
        .find(|c| c.section == ConflictSection::Note)
        .expect("note scope conflict");
    assert_eq!(note_conflict.field, "scope");
    let ai_conflict = conflict
        .document
        .iter()
        .find(|c| c.section == ConflictSection::AiProvider)
        .expect("ai base_url conflict");
    assert_eq!(ai_conflict.field, "base_url");

    // Pick local Host scope for note and remote confirmed non-loopback HTTP URL for AI provider.
    let answers = std::collections::BTreeMap::from([
        (note_conflict.key.clone(), MergeSide::Local),
        (ai_conflict.key.clone(), MergeSide::Remote),
    ]);
    match b
        .service
        .resolve_records(&[], &answers)
        .expect("resolves without corrupt error")
    {
        SyncOutcome::Merged(report) => {
            assert_eq!(
                report.state.notes.get(note_id).expect("note").scope(),
                &NoteScope::Host { host_id }
            );
            let provider = report
                .state
                .ai_providers
                .get(provider_id)
                .expect("provider");
            assert_eq!(provider.base_url(), "http://10.0.0.2:8080/v1");
            assert!(provider.allow_insecure_http());
        }
        other => panic!("expected clean merged outcome, got {other:?}"),
    }
}

#[test]
fn webdav_v2_three_way_merges_note_pinned_and_task_checkbox_edits_cleanly() {
    use shellune_core::NoteScope;

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("note-pin-a", Platform::Linux);
    let b = Machine::new("note-pin-b", Platform::Macos);
    a.connect(&server);
    b.connect(&server);

    let mut note_id = shellune_core::NoteId::new();
    a.edit(|state| {
        note_id = state
            .notes
            .create(
                "Incident Checklist",
                ["ops".to_owned()],
                NoteScope::Global,
                "- [ ] Check disk\n- [ ] Reload nginx",
                100,
            )
            .expect("note");
    });
    expect_uploaded(a.service.sync());
    expect_pulled(b.service.sync());

    // Machine A pins the note and uploads.
    a.edit(|state| {
        state.notes.set_pinned(note_id, true, 120).expect("pinned");
    });
    expect_uploaded(a.service.sync());

    // Machine B concurrently checks the first task checkbox and syncs.
    b.edit(|state| {
        assert!(
            state
                .notes
                .toggle_task_line(note_id, 0, 125)
                .expect("toggled")
        );
    });
    match b.service.sync().expect("syncs cleanly") {
        SyncOutcome::Merged(report) => {
            let note = report.state.notes.get(note_id).expect("note");
            assert!(note.pinned(), "pin from A preserved");
            assert_eq!(
                note.body(),
                "- [x] Check disk\n- [ ] Reload nginx",
                "task checkbox toggle from B preserved"
            );
        }
        other => panic!("expected auto-merge without conflict, got {other:?}"),
    }

    // Machine A pulls the merged state and sees both changes.
    expect_pulled(a.service.sync());
    let a_note = a.load().notes.get(note_id).expect("note").clone();
    assert!(a_note.pinned());
    assert_eq!(a_note.body(), "- [x] Check disk\n- [ ] Reload nginx");
}

fn identity_key_for(algorithm: &str, seed: u8) -> shellune_storage::HostKey {
    shellune_storage::HostKey::new(
        algorithm,
        shellune_core::sha256_fingerprint(&[seed; 32]).expect("fingerprint"),
        format!("{algorithm} AAAAidentity-{seed}"),
    )
    .expect("identity")
}

#[test]
fn webdav_v2_three_way_merges_multi_algorithm_trust_and_respects_legacy_host_port_baselines() {
    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let rsa_key = identity_key_for("ssh-rsa", 1);
    let ed_key = identity_key_for("ssh-ed25519", 2);
    let ecdsa_key = identity_key_for("ecdsa-sha2-nistp256", 3);

    let (a, b) = synced_vault_pair("multi-alg-trust", &server, |content| {
        let mut trust = shellune_storage::HostTrust::new();
        trust
            .accept("web.example", 22, &rsa_key, 100)
            .expect("accept rsa");
        content.set_trust(trust);
    });

    // Simulate a legacy v0.4.60 baseline on B that stored "web.example:22" without "|algorithm".
    let state_store_b = crate::SyncStateStore::at(&b.root);
    let mut legacy_state = state_store_b.load();
    let base = legacy_state.vault.as_mut().expect("vault baseline");
    base.trust.clear();
    base.trust
        .insert("web.example:22".to_owned(), rsa_key.fingerprint.clone());
    state_store_b
        .save(&legacy_state)
        .expect("save legacy baseline");

    // Machine A adds ssh-ed25519 for web.example:22 and uploads.
    let mut a_vault = open_vault(&a);
    let mut a_trust = a_vault.trust().clone();
    a_trust
        .accept("web.example", 22, &ed_key, 200)
        .expect("accept ed25519");
    a_vault.set_trust(a_trust);
    save_vault(&a, &a_vault);
    expect_uploaded(a.service.sync());

    // Machine B concurrently adds ecdsa-sha2-nistp256 for the SAME web.example:22.
    let mut b_vault = open_vault(&b);
    let mut b_trust = b_vault.trust().clone();
    b_trust
        .accept("web.example", 22, &ecdsa_key, 201)
        .expect("accept ecdsa");
    b_vault.set_trust(b_trust);
    save_vault(&b, &b_vault);

    // Three-way merge must succeed cleanly with zero conflicts, preserving all 3 algorithms!
    match b.service.sync().expect("syncs") {
        SyncOutcome::Merged(_) => {}
        other => panic!("expected clean multi-algorithm merge, got {other:?}"),
    }
    let merged_b = open_vault(&b);
    assert_eq!(merged_b.trust().entries_for("web.example", 22).len(), 3);
    assert_eq!(
        merged_b
            .trust()
            .entry_for("web.example", 22, "ssh-rsa")
            .map(|e| e.fingerprint()),
        Some(rsa_key.fingerprint.as_str())
    );
    assert_eq!(
        merged_b
            .trust()
            .entry_for("web.example", 22, "ssh-ed25519")
            .map(|e| e.fingerprint()),
        Some(ed_key.fingerprint.as_str())
    );
    assert_eq!(
        merged_b
            .trust()
            .entry_for("web.example", 22, "ecdsa-sha2-nistp256")
            .map(|e| e.fingerprint()),
        Some(ecdsa_key.fingerprint.as_str())
    );
    // The updated baseline on B now writes v2 host:port|algorithm keys.
    let updated_base = state_store_b.load().vault.expect("baseline");
    assert_eq!(
        updated_base
            .trust
            .get(&crate::trust_baseline_key("web.example", 22, "ssh-ed25519"))
            .map(String::as_str),
        Some(ed_key.fingerprint.as_str())
    );

    // Machine A pulls and also gets all 3 algorithms.
    expect_pulled(a.service.sync());
    assert_eq!(
        open_vault(&a).trust().entries_for("web.example", 22).len(),
        3
    );
}

#[test]
fn auto_remembered_secret_syncs_and_local_master_and_window_bounds_never_leak() {
    use shellune_core::{
        AuthMethodKind, AutoReconnectConfig, PaneNode, PaneTarget, PanelConfig, SavedWindowBounds,
        SshSecurityProfile, TerminalMode, WindowWorkspace, WorkspaceSnapshot, WorkspaceTab,
    };
    use shellune_storage::{LocalMasterStore, WorkspaceStore};

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("auto-secret-a", Platform::Linux);
    let b = Machine::new("auto-secret-b", Platform::Macos);
    a.connect(&server);
    b.connect(&server);

    let mut host = HostConfig::new("auto-box", "10.20.0.5", 22, "deploy").expect("host");
    let host_id = host.id();
    host.set_auth(Some(AuthMethodKind::Auto));
    host.set_remember_secret(true);
    host.set_security_profile(Some(SshSecurityProfile::StrictPostQuantum));
    host.set_auto_reconnect(Some(AutoReconnectConfig {
        enabled: true,
        max_attempts: 4,
        initial_delay_secs: 3,
        max_delay_secs: 20,
    }));
    assert!(host.remembers_secret());
    a.edit(|state| {
        state.hosts.insert(host.clone()).expect("insert");
        state.preferences.ssh_security_profile = Some(SshSecurityProfile::StrictPostQuantum);
        state.preferences.terminal_font_family = Some("JetBrains Mono".to_owned());
        state.preferences.terminal_copy_on_select = Some(false);
        state.preferences.files_dock_width = Some(412.0);
    });

    // Write device-local v2 multi-window workspace bounds on machine A.
    let tab = WorkspaceTab::new(
        "Ops",
        PaneNode::leaf(PaneTarget::remote(host_id), TerminalMode::Classic),
    )
    .expect("tab");
    let win = WindowWorkspace::new(vec![tab], PanelConfig::default())
        .expect("win")
        .with_bounds(Some(
            SavedWindowBounds::new(100, 120, 1440, 900, false).expect("bounds"),
        ))
        .expect("bounds");
    WorkspaceStore::at(&a.root)
        .save(&WorkspaceSnapshot::from_windows(vec![win]).expect("snap"))
        .expect("save workspace");

    // Create a vault on machine A protected by a device-local master passphrase!
    let mut vault = VaultContent::new();
    vault.set_host_secret(host_id, SecretString::new("auto-secret-pw"), "dev-a");
    let master = LocalMasterStore::at(&a.root);
    let unlocked_local = master
        .enable(
            &SecretString::new("machine-a-master-pass"),
            KdfParams::new(64, 1, 1).expect("kdf"),
            &*a.secrets,
        )
        .expect("enable master");
    VaultStore::at(&a.root)
        .save(
            &vault,
            &[host],
            &[UnsealSource::LocalSecret(unlocked_local.clone())],
            KdfParams::new(64, 1, 1).expect("kdf"),
            &*a.secrets,
        )
        .expect("save vault");

    // Machine A syncs using its unlocked local secret; OS keyring must stay clean of VaultLocalUnseal!
    let a_service = a.service.clone().with_local_unseal(Some(unlocked_local));
    expect_uploaded(a_service.sync());
    assert!(
        a.secrets
            .load_app(AppSecret::VaultLocalUnseal)
            .unwrap()
            .is_none(),
        "sync must never leak local secret back to plain OS keyring when master passphrase is active"
    );

    // Inspect uploaded cloud document: neither window bounds nor master passphrase nor files_dock_width leaked!
    let cloud_bytes = server
        .file(&format!("{}/shellune-data.json", crate::DEFAULT_REMOTE_DIR))
        .expect("cloud bytes");
    let cloud_text = String::from_utf8(cloud_bytes).expect("utf8");
    assert!(!cloud_text.contains("1440"), "window bounds must not leak");
    assert!(
        !cloud_text.contains("shellune-local-master"),
        "local master file must not leak"
    );
    assert!(
        !cloud_text.contains("machine-a-master-pass"),
        "master passphrase must not leak"
    );
    assert!(
        !cloud_text.contains("files_dock_width"),
        "device-local SFTP dock width must not leak"
    );

    // Machine B pulls and receives Auto host + remembered password + security profile + terminal prefs!
    expect_pulled(b.service.sync());
    let b_state = b.load();
    let b_host = b_state.hosts.host(host_id).expect("host arrived");
    assert_eq!(b_host.auth(), Some(AuthMethodKind::Auto));
    assert!(
        b_host.remembers_secret(),
        "Auto host must retain remembers_secret after WebDAV v2 pull"
    );
    assert_eq!(
        b_host.security_profile(),
        Some(SshSecurityProfile::StrictPostQuantum)
    );
    assert!(b_host.auto_reconnect().expect("auto_reconnect").enabled);
    assert_eq!(
        b_state.preferences.ssh_security_profile,
        Some(SshSecurityProfile::StrictPostQuantum)
    );
    assert_eq!(
        b_state.preferences.terminal_font_family.as_deref(),
        Some("JetBrains Mono")
    );
    assert_eq!(b_state.preferences.files_dock_width, None);
    let b_vault = open_vault(&b);
    assert_eq!(
        b_vault.host_secret(host_id).map(|s| s.expose()),
        Some("auto-secret-pw")
    );
    assert!(!LocalMasterStore::at(&b.root).is_configured());
}

#[test]
fn first_sync_does_not_overwrite_remote_note_templates_or_ai_rules_when_notes_and_providers_are_empty()
 {
    // Case 1: Remote has ONLY a custom NoteTemplate (0 notes, 0 hosts).
    let server_notes = WebDavServer::start(USER, DAV_PASSWORD);
    let remote_note_machine = Machine::new("first-sync-note-tpl-remote", Platform::Linux);
    let local_note_machine = Machine::new("first-sync-note-tpl-local", Platform::Linux);
    remote_note_machine.connect(&server_notes);
    local_note_machine.connect(&server_notes);

    let mut tpl_id = String::new();
    remote_note_machine.edit(|state| {
        tpl_id = state
            .notes
            .create_template(
                "Incident Checklist",
                "Incident: {{service}}",
                ["ops".to_owned()],
                "## Triage\n",
            )
            .expect("create note template");
    });
    expect_uploaded(remote_note_machine.service.sync());
    let before_notes_remote = server_notes.file(REMOTE_PATH).expect("remote uploaded");

    local_note_machine.edit(|state| {
        state
            .hosts
            .insert(HostConfig::new("local-only", "10.0.0.9", 22, "root").expect("host"))
            .expect("insert");
    });
    match local_note_machine.service.sync().expect("sync outcome") {
        SyncOutcome::Conflict(report) => {
            assert!(
                report.first_sync,
                "first sync against remote custom note templates must raise a first-sync conflict"
            );
        }
        other => {
            panic!("expected first-sync conflict protecting remote note templates, got {other:?}")
        }
    }
    assert_eq!(
        server_notes.file(REMOTE_PATH).expect("remote intact"),
        before_notes_remote,
        "remote custom note template must not be overwritten on first sync"
    );

    // Case 2: Remote has ONLY AI global system rule + slash template (0 providers, 0 hosts).
    let server_ai = WebDavServer::start(USER, DAV_PASSWORD);
    let remote_ai_machine = Machine::new("first-sync-ai-rules-remote", Platform::Linux);
    let local_ai_machine = Machine::new("first-sync-ai-rules-local", Platform::Linux);
    remote_ai_machine.connect(&server_ai);
    local_ai_machine.connect(&server_ai);

    remote_ai_machine.edit(|state| {
        state
            .ai_providers
            .set_global_system_prompt(Some("Always check backups first.".to_owned()))
            .expect("global rule");
        state
            .ai_providers
            .create_slash_template("triage", "Triage", "Inspect system health")
            .expect("slash template");
    });
    expect_uploaded(remote_ai_machine.service.sync());
    let before_ai_remote = server_ai.file(REMOTE_PATH).expect("remote uploaded");

    local_ai_machine.edit(|state| {
        state
            .hosts
            .insert(HostConfig::new("local-box", "10.0.0.10", 22, "root").expect("host"))
            .expect("insert");
    });
    match local_ai_machine.service.sync().expect("sync outcome") {
        SyncOutcome::Conflict(report) => {
            assert!(
                report.first_sync,
                "first sync against remote AI rules/slash templates must raise a first-sync conflict"
            );
        }
        other => panic!(
            "expected first-sync conflict protecting remote AI rules/templates, got {other:?}"
        ),
    }
    assert_eq!(
        server_ai.file(REMOTE_PATH).expect("remote intact"),
        before_ai_remote,
        "remote AI rules and slash templates must not be overwritten on first sync"
    );
    let _ = tpl_id;
}

#[test]
fn sync_strips_device_local_mcp_client_secrets_from_cloud_and_preserves_them_locally() {
    use shellune_core::ExternalMcpServerId;
    use shellune_storage::{KeySource, PassphrasePurpose, VaultMcpClientSecretRecord};

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let cred_a = CredentialId::new();
    let cred_b = CredentialId::new();
    let mcp_a = ExternalMcpServerId::new();
    let mcp_b = ExternalMcpServerId::new();

    // Start with a synced pair A and B holding a shared credential.
    let (a, b) = synced_vault_pair("mcp-client-secrets-local-only", &server, |content| {
        content
            .insert_credential(credential_named(cred_a, "Prod login", 1, VAULT_SECRET))
            .expect("inserts");
    });

    // Machine A stores device-local external MCP secrets alongside a new shared credential,
    // then pushes to the cloud.
    let mut a_vault = open_vault(&a);
    let mut rec_a = VaultMcpClientSecretRecord::default();
    rec_a.set_env("GITHUB_TOKEN", SecretString::new("ghp_machine_a_secret"));
    rec_a.set_header("Authorization", SecretString::new("Bearer machine-a-hdr"));
    a_vault.set_mcp_client_secret(mcp_a, rec_a);
    a_vault
        .insert_credential(credential_named(cred_b, "Staging login", 2, "staging-pw"))
        .expect("inserts cred_b");
    save_vault(&a, &a_vault);

    // Machine B stores its own distinct device-local external MCP secrets.
    let mut b_vault = open_vault(&b);
    let mut rec_b = VaultMcpClientSecretRecord::default();
    rec_b.set_env("OPS_TOKEN", SecretString::new("ops_machine_b_secret"));
    b_vault.set_mcp_client_secret(mcp_b, rec_b);
    save_vault(&b, &b_vault);

    // A uploads: cloud vault MUST NOT contain A's mcp_client_secrets, and A keeps them locally.
    expect_uploaded(a.service.sync());
    let cloud_bytes = server.file(REMOTE_PATH).expect("remote uploaded");
    let cloud_doc = ShelluneData::from_json(&cloud_bytes).expect("valid cloud doc");
    let cloud_vault = cloud_doc
        .vault()
        .expect("cloud carries vault")
        .open(&KeySource::Passphrase {
            purpose: PassphrasePurpose::WebDavPassword,
            value: SecretString::new(DAV_PASSWORD),
        })
        .expect("cloud vault opens");
    assert!(
        !cloud_vault.has_mcp_client_secret_records(),
        "cloud vault must never carry device-local mcp_client_secrets"
    );
    assert!(cloud_vault.credential(cred_b).is_some());

    let a_after_upload = open_vault(&a);
    assert_eq!(
        a_after_upload
            .mcp_client_secret(mcp_a)
            .and_then(|r| r.env_value("GITHUB_TOKEN"))
            .map(SecretString::expose),
        Some("ghp_machine_a_secret"),
        "machine A must retain its local mcp_client_secrets after upload"
    );
    assert_eq!(
        a_after_upload
            .mcp_client_secret(mcp_a)
            .and_then(|r| r.header_value("Authorization"))
            .map(SecretString::expose),
        Some("Bearer machine-a-hdr")
    );

    // B pulls A's credential update: B adopts cred_b, preserves its own mcp_b, and never receives mcp_a.
    expect_pulled(b.service.sync());
    let b_after_pull = open_vault(&b);
    assert!(b_after_pull.credential(cred_b).is_some());
    assert!(
        b_after_pull.mcp_client_secret(mcp_a).is_none(),
        "machine B must never receive machine A's device-local mcp_client_secrets"
    );
    assert_eq!(
        b_after_pull
            .mcp_client_secret(mcp_b)
            .and_then(|r| r.env_value("OPS_TOKEN"))
            .map(SecretString::expose),
        Some("ops_machine_b_secret"),
        "machine B must preserve its local mcp_client_secrets across pull/apply_remote_vault"
    );

    // Verify UseLocal on B also keeps B's mcp_client_secrets local and stripped from cloud.
    expect_uploaded(b.service.resolve(Resolution::UseLocal));
    let cloud_after_use_local = ShelluneData::from_json(&server.file(REMOTE_PATH).expect("remote"))
        .expect("doc")
        .vault()
        .expect("vault")
        .open(&KeySource::Passphrase {
            purpose: PassphrasePurpose::WebDavPassword,
            value: SecretString::new(DAV_PASSWORD),
        })
        .expect("opens");
    assert!(
        !cloud_after_use_local.has_mcp_client_secret_records(),
        "use_local must never upload device-local mcp_client_secrets to cloud"
    );
    assert_eq!(
        open_vault(&b)
            .mcp_client_secret(mcp_b)
            .and_then(|r| r.env_value("OPS_TOKEN"))
            .map(SecretString::expose),
        Some("ops_machine_b_secret"),
        "use_local must preserve local mcp_client_secrets on disk"
    );

    // Verify UseRemote on A preserves A's device-local mcp_client_secrets while adopting B's vault.
    expect_pulled(a.service.resolve(Resolution::UseRemote));
    assert_eq!(
        open_vault(&a)
            .mcp_client_secret(mcp_a)
            .and_then(|r| r.env_value("GITHUB_TOKEN"))
            .map(SecretString::expose),
        Some("ghp_machine_a_secret"),
        "use_remote must preserve machine A's device-local mcp_client_secrets"
    );
    assert!(
        open_vault(&a).mcp_client_secret(mcp_b).is_none(),
        "machine A must not receive machine B's device-local mcp_client_secrets"
    );
}

#[test]
fn switching_to_separate_vault_passphrase_without_local_unseal_preserves_mcp_client_secrets() {
    use shellune_core::ExternalMcpServerId;
    use shellune_storage::{KeySource, PassphrasePurpose, VaultMcpClientSecretRecord};

    let server = WebDavServer::start(USER, DAV_PASSWORD);
    let a = Machine::new("sep-pass-mcp-fallback", Platform::Linux);
    a.connect(&server);

    let credential = CredentialId::new();
    let mcp_server = ExternalMcpServerId::new();
    let mut vault = VaultContent::new();
    vault
        .insert_credential(credential_named(credential, "Prod login", 1, VAULT_SECRET))
        .expect("inserts credential");
    let mut mcp_rec = VaultMcpClientSecretRecord::default();
    mcp_rec.set_env("GITHUB_TOKEN", SecretString::new("ghp_local_rotate_keep"));
    mcp_rec.set_header(
        "Authorization",
        SecretString::new("Bearer local-rotate-hdr"),
    );
    vault.set_mcp_client_secret(mcp_server, mcp_rec);

    // Seal the existing local vault ONLY with WebDavPassword (no VaultLocalUnseal
    // entry in the OS credential store).
    VaultStore::at(&a.root)
        .save(
            &vault,
            &[],
            &[UnsealSource::WebDavPassword(SecretString::new(
                DAV_PASSWORD,
            ))],
            cheap_kdf(),
            &*a.secrets,
        )
        .expect("saved vault with WebDavPassword only");
    assert!(
        a.secrets
            .load_app(AppSecret::VaultLocalUnseal)
            .expect("store readable")
            .is_none(),
        "precondition: no VaultLocalUnseal exists yet"
    );

    // Switch to separate_vault_passphrase = true with a brand-new SyncPassphrase.
    // save_local_vault must fall back to AppSecret::WebDavPassword (matching
    // open_local_vault) to open the existing on-disk vault and preserve mcp_client_secrets.
    let separate = SecretString::new("rotated-separate-sync-passphrase");
    a.service
        .set_passphrase(Some(&separate))
        .expect("saved passphrase");
    a.update_config(|config| config.separate_vault_passphrase = true);
    expect_uploaded(a.service.sync());

    // Cloud vault is wrapped with the new SyncPassphrase and holds no mcp_client_secrets.
    let cloud_doc =
        ShelluneData::from_json(&server.file(REMOTE_PATH).expect("uploaded")).expect("doc");
    let cloud_vault = cloud_doc
        .vault()
        .expect("cloud carries vault")
        .open(&KeySource::Passphrase {
            purpose: PassphrasePurpose::SyncPassphrase,
            value: separate.clone(),
        })
        .expect("cloud vault opens with separate passphrase");
    assert!(cloud_vault.credential(credential).is_some());
    assert!(
        !cloud_vault.has_mcp_client_secret_records(),
        "cloud vault must never carry device-local mcp_client_secrets"
    );

    // Local vault on disk is now re-wrapped with LocalMachine + SyncPassphrase and
    // preserves the existing device-local mcp_client_secrets.
    let local_after = VaultStore::at(&a.root)
        .open(&UnsealSource::SyncPassphrase(separate), &*a.secrets)
        .expect("local vault opens with separate passphrase");
    let kept = local_after
        .mcp_client_secret(mcp_server)
        .expect("device-local mcp_client_secrets must be preserved across passphrase switch");
    assert_eq!(
        kept.env_value("GITHUB_TOKEN").map(SecretString::expose),
        Some("ghp_local_rotate_keep")
    );
    assert_eq!(
        kept.header_value("Authorization").map(SecretString::expose),
        Some("Bearer local-rotate-hdr")
    );
}
