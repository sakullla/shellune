//! Sync between "machines" (separate data directories) through the in-process
//! WebDAV server.
//!
//! Every machine keeps its passwords in its own [`MemorySecrets`], so the
//! credential store of the computer running the tests is never touched.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use shellune_core::{
    AuthMethodKind, ConnectionRecord, CredentialId, CredentialMeta, HostConfig, HostId,
    SecretString, VaultRecordVersion,
};
use shellune_storage::{
    ForwardStore, GroupStore, HostStore, KdfParams, LocalData, LocalState, MemorySecrets, Platform,
    PortableError, PreferencesStore, SecretAccess, SecretStore, ShelluneData, SnippetStore,
    TrustStore, UnsealSource, VaultContent, VaultCredentialRecord, VaultStore, VaultStoreError,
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

fn remote_text(server: &WebDavServer) -> String {
    String::from_utf8(server.file(REMOTE_PATH).expect("a remote file")).expect("utf-8")
}

fn remote_document(server: &WebDavServer) -> ShelluneData {
    ShelluneData::from_json(&server.file(REMOTE_PATH).expect("a remote file")).expect("readable")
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

/// Changes the address of `name`: a change of the records, not of the recents.
fn readdress(state: &mut LocalState, name: &str, address: &str) {
    let id = id_of(state, name);
    let ConnectionRecord::Ssh(mut host) = state.hosts.connection(id).expect("present") else {
        panic!("an SSH host");
    };
    host.set_address(address).expect("address");
    state.hosts.update(host, id).expect("updated");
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
