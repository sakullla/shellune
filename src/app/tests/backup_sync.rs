//! Backup and synchronisation: nothing is replaced, dropped or overwritten unasked.

use super::*;

/// A host that signs in with a password and remembers it.
fn password_host(name: &str, address: &str) -> HostConfig {
    let mut host = stored_host(name, address, 22, "deploy", None);
    host.set_auth(Some(shellune_core::AuthMethodKind::Password));
    host.set_remember_secret(true);
    host
}

const SYNC_USER: &str = "alice";

const SYNC_PASSWORD: &str = "dav-password-4711";

/// The cloud file's path under the test server's account.
fn cloud_path() -> String {
    format!(
        "{}/{}",
        shellune_sync::DEFAULT_REMOTE_DIR,
        shellune_sync::REMOTE_FILE_NAME
    )
}

/// The names of the hosts the cloud file holds, sorted; empty when there is no file.
fn cloud_host_names(server: &shellune_sync::testing::WebDavServer) -> Vec<String> {
    let Some(bytes) = server.file(&cloud_path()) else {
        return Vec::new();
    };
    let document =
        shellune_storage::ShelluneData::from_json(&bytes).expect("the cloud file is a document");
    let mut names: Vec<String> = document
        .shared()
        .hosts()
        .hosts()
        .iter()
        .map(|host| host.name().to_owned())
        .collect();
    names.sort();
    names
}

/// Points a data directory at the test server and keeps the WebDAV password in the
/// machine's own credential store, as saving the sync page does.
fn configure_sync(
    dir: &TempDir,
    secrets: &shellune_storage::MemorySecrets,
    server: &shellune_sync::testing::WebDavServer,
    auto: bool,
) {
    use shellune_storage::SecretStore as _;
    let mut config = shellune_sync::SyncConfig::new(server.url(), SYNC_USER);
    config.auto = auto;
    shellune_sync::SyncConfigStore::at(dir.path())
        .save(&config)
        .expect("the sync settings are written");
    secrets
        .save_app(
            shellune_storage::AppSecret::WebDavPassword,
            &shellune_core::SecretString::new(SYNC_PASSWORD),
        )
        .expect("the password is kept");
}

/// Another machine: a sync service over its own directory and credential store.
fn other_machine(
    dir: &TempDir,
    server: &shellune_sync::testing::WebDavServer,
) -> shellune_sync::SyncService {
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    configure_sync(dir, &secrets, server, true);
    shellune_sync::SyncService::new(
        shellune_storage::LocalData::at(dir.path()),
        shellune_storage::Platform::current(),
        secrets,
    )
    .with_kdf(shellune_storage::KdfParams::new(8, 1, 1).expect("cheap parameters"))
}

/// Lets the debounce after a change run out, and the upload it starts finish.
fn after_debounce(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();
}

/// Lets one automatic check of the cloud come round, and finish.
fn after_poll(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15 * 60 + 1));
    cx.run_until_parked();
}

fn sync_marker(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> Option<&'static str> {
    cx.update(|_window, app| view.read(app).sync_marker_for_test())
}

fn sync_conflict_open(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).sync_conflict_open_for_test())
}

fn first_host_id(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> HostId {
    cx.update(|_window, app| view.read(app).book().hosts()[0].id())
}

/// Sets up a conflict: A and B synced once, then both changed, and A uploaded first.
fn conflicting_machines<'a>(
    cx: &'a mut TestAppContext,
    server: &shellune_sync::testing::WebDavServer,
    machine_a: &TempDir,
    machine_b: &TempDir,
) -> (
    Entity<ShelluneView>,
    &'a mut VisualTestContext,
    shellune_sync::SyncService,
) {
    seed(
        &machine_a.store(),
        vec![stored_host("alpha", "10.0.0.1", 22, "root", None)],
    );
    let a = other_machine(machine_a, server);
    let _ = a.sync().expect("A uploads");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    configure_sync(machine_b, &secrets, server, true);
    let (view, cx) = sync_window(cx, machine_b, &secrets, Destination::Settings);
    assert_eq!(host_names(&view, cx), vec!["alpha"]);

    // Both sides change the same field of one host - a real conflict; A also
    // adds a host and B marks a favourite, which alone would merge.
    let mut book = machine_a.store().load().expect("A's hosts read");
    let mut alpha_a = book.hosts()[0].clone();
    alpha_a.set_address("10.0.0.9").expect("a valid address");
    book.update(alpha_a.clone(), alpha_a.id())
        .expect("A's alpha changes");
    book.apply(&HostEdit::create(stored_host(
        "from-a", "10.0.0.7", 22, "root", None,
    )))
    .expect("A adds a host");
    machine_a.store().save(&book).expect("A saves");
    let _ = a.sync().expect("A uploads its change");
    let alpha = first_host_id(&view, cx);
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.edit_connection_for_test(alpha, cx));
    });
    cx.run_until_parked();
    clear_field(cx, "hosts.field.address", "10.0.0.1".len());
    type_into(cx, "hosts.field.address", "10.0.0.8");
    click(cx, "hosts.save");
    cx.run_until_parked();
    toggle_favorite(&view, cx, alpha);
    after_debounce(cx);
    (view, cx, a)
}

/// The host names saved in a data directory, sorted.
fn names_on_disk(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = dir
        .store()
        .load()
        .expect("the host file reads")
        .hosts()
        .iter()
        .map(|host| host.name().to_owned())
        .collect();
    names.sort();
    names
}

fn hold_sync_finish(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) {
    cx.update(|_window, app| view.update(app, |view, _cx| view.hold_sync_finish_for_test()));
}

fn sync_finish_held(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).sync_finish_held_for_test())
}

fn release_sync_finish(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| view.release_sync_finish_for_test(cx));
    });
    cx.run_until_parked();
}

fn data_writes_held(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).data_writes_held_for_test())
}

fn exit_waiting(view: &Entity<ShelluneView>, cx: &mut VisualTestContext) -> bool {
    cx.update(|_window, app| view.read(app).exit_waiting_for_test())
}

/// Writes a version 2 backup of `hosts` carrying `vault`, sealed under
/// `passphrase`: what a machine that exports its whole vault writes (R9).
fn write_vault_backup(
    path: &std::path::Path,
    hosts: Vec<HostConfig>,
    vault: &shellune_storage::VaultContent,
    passphrase: &str,
) {
    let mut local = shellune_storage::LocalState::default();
    for host in hosts {
        local
            .hosts
            .apply(&HostEdit::create(host))
            .expect("the host is inserted");
    }
    let kdf = shellune_storage::KdfParams::new(8, 1, 1).expect("a cheap cost is accepted");
    let cipher = shellune_storage::VaultCipher::export_copy(
        vault,
        &shellune_core::SecretString::new(passphrase),
        kdf,
    )
    .expect("the vault is sealed");
    let mut options = shellune_storage::ExportOptions::new(shellune_storage::Platform::current());
    options.kdf = kdf;
    options = options.with_vault(cipher);
    shellune_storage::ShelluneData::export_from_vault(&local, &options, None, None)
        .expect("the backup is made")
        .document
        .write_to(path)
        .expect("the backup is written");
}

/// Reads a version 2 backup into the window and opens its vault, leaving the
/// preview on screen.
fn open_vault_backup(
    view: &Entity<ShelluneView>,
    cx: &mut VisualTestContext,
    path: &std::path::Path,
    passphrase: &str,
) {
    read_backup(view, cx, path);
    assert_eq!(backup_stage(view, cx), Some("import.vault-locked"));
    type_into(cx, "backup.import.vault.passphrase", passphrase);
    click(cx, "backup.import.vault.unlock");
    cx.run_until_parked();
    assert_eq!(backup_stage(view, cx), Some("import.preview"));
}

/// Writes a plain (no vault, no sealed passwords) portable backup carrying `ai_providers`.
fn write_plain_ai_backup(path: &std::path::Path, ai_providers: shellune_core::AiProviderBook) {
    let local = shellune_storage::LocalState {
        ai_providers,
        ..Default::default()
    };
    let options = shellune_storage::ExportOptions::new(shellune_storage::Platform::current());
    shellune_storage::ShelluneData::export_from_vault(&local, &options, None, None)
        .expect("plain backup made")
        .document
        .write_to(path)
        .expect("plain backup written");
}

#[gpui::test]
async fn exporting_a_backup_asks_for_one_passphrase_twice_and_names_unreadable_passwords(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("backup-export");
    let prod = password_host("prod", "10.0.0.1");
    let lab = password_host("lab", "10.0.0.2");
    let prod_id = prod.id();
    seed(&dir.store(), vec![prod, lab]);
    let (view, cx) = settings_view(cx, &dir);
    // Only prod's password is in the vault; lab remembers one the vault does not
    // have, which the export reports by name rather than silently leaving out.
    let secrets = cx.update(|_window, app| view.read(app).secrets_for_test());
    seed_host_secrets(&dir, secrets.as_ref(), &[(prod_id, "hunter2-secret")]);

    click(cx, "settings.category.data");
    click(cx, "settings.backup.export");
    assert_eq!(backup_stage(&view, cx), Some("export"));
    assert!(
        cx.debug_bounds("backup.export.plain").is_some(),
        "without the box ticked the dialog says no password goes along"
    );

    // Ticking the box asks for the passphrase, and the export cannot start without it.
    click(cx, "backup.export.secrets");
    assert!(cx.debug_bounds("backup.export.passphrase").is_some());
    assert!(cx.debug_bounds("backup.export.confirm").is_some());
    assert!(cx.debug_bounds("backup.export.refusal").is_some());
    click(cx, "backup.export.save");
    assert!(
        !cx.did_prompt_for_new_path(),
        "no file is asked for while the passphrase is missing"
    );

    // Two different passphrases are refused as well.
    type_into(cx, "backup.export.passphrase", "pass-one");
    type_into(cx, "backup.export.confirm", "pass-two");
    assert_eq!(
        cx.update(|_window, app| view.read(app).export_refusal_for_test(app)),
        Some(copy::ENGLISH_BACKUP.passphrase_mismatch)
    );
    assert!(cx.debug_bounds("backup.export.refusal").is_some());
    click(cx, "backup.export.save");
    assert!(!cx.did_prompt_for_new_path());

    // The same passphrase twice lets the save dialog open.
    assert_eq!(
        cx.update(|_window, app| view.read(app).export_passphrases_for_test(app)),
        Some(("pass-one".to_owned(), "pass-two".to_owned()))
    );
    clear_field(cx, "backup.export.confirm", 8);
    type_into(cx, "backup.export.confirm", "pass-one");
    assert_eq!(
        cx.update(|_window, app| view.read(app).export_passphrases_for_test(app)),
        Some(("pass-one".to_owned(), "pass-one".to_owned()))
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).export_refusal_for_test(app)),
        None
    );
    click(cx, "backup.export.save");
    assert!(
        cx.did_prompt_for_new_path(),
        "the system's save dialog opens"
    );
    let target = dir.path().join("my-backup.json");
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_directory| Some(chosen));
    cx.run_until_parked();

    assert_eq!(backup_stage(&view, cx), Some("export.done"));
    let (path, secrets, _vault, unreadable, missing) = cx
        .update(|_window, app| view.read(app).export_report_for_test())
        .expect("the dialog reports what it wrote");
    assert_eq!(path, target);
    assert_eq!(secrets, Some(1), "prod's password is in the file");
    assert!(unreadable.is_empty(), "the store answered every read");
    assert_eq!(
        missing,
        vec!["lab".to_owned()],
        "lab's is named as missing from the store"
    );
    assert!(cx.debug_bounds("backup.export.report").is_some());
    assert!(cx.debug_bounds("backup.export.missing").is_some());

    // The file holds the password only sealed, and the passphrase opens it.
    let text = std::fs::read_to_string(&target).expect("the backup was written");
    assert!(
        !text.contains("hunter2-secret"),
        "no password in clear text"
    );
    let document = shellune_storage::ShelluneData::read(&target).expect("the backup reads");
    assert!(document.has_secrets());
    assert_eq!(document.shared().hosts().hosts().len(), 2);
    let bundle = document
        .open_secrets(&shellune_core::SecretString::new("pass-one"))
        .expect("the passphrase opens the passwords");
    assert_eq!(
        bundle.get(prod_id).map(shellune_core::SecretString::expose),
        Some("hunter2-secret")
    );
}

#[gpui::test]
async fn importing_a_backup_previews_the_counts_then_merges_and_reloads_the_lists(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("backup-merge");
    seed(
        &dir.store(),
        vec![stored_host("gamma", "10.0.0.3", 22, "root", None)],
    );
    let backup = dir.path().join("from-elsewhere.json");
    let mut alpha = stored_host("alpha", "10.0.0.1", 22, "root", Some("prod"));
    alpha.set_auth(Some(shellune_core::AuthMethodKind::KeyFile));
    alpha.set_identity_file(Some("/nowhere/shellune-test/id_missing"));
    let beta = stored_host("beta", "10.0.0.2", 22, "root", None);
    write_backup(&backup, vec![alpha, beta], None, &[]);
    let (view, cx) = settings_view(cx, &dir);

    read_backup(&view, cx, &backup);
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    let (hosts, _groups, _snippets, secrets, missing) = cx
        .update(|_window, app| view.read(app).backup_preview_for_test())
        .expect("the preview is on screen");
    assert_eq!((hosts.added, hosts.updated, hosts.removed), (2, 0, 0));
    assert_eq!(secrets, 0);
    assert_eq!(
        missing,
        vec!["/nowhere/shellune-test/id_missing".to_owned()],
        "the private key that is not on this computer is named"
    );
    for selector in [
        "backup.import.source",
        "backup.count.hosts",
        "backup.count.groups",
        "backup.count.secrets",
        "backup.import.keys",
        "backup.mode",
    ] {
        assert!(
            cx.debug_bounds(selector).is_some(),
            "the preview does not draw {selector}"
        );
    }
    assert_eq!(
        host_names(&view, cx),
        vec!["gamma"],
        "a preview writes nothing"
    );

    click(cx, "backup.import.apply");
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));
    assert_eq!(
        host_names(&view, cx),
        vec!["alpha", "beta", "gamma"],
        "the list shows the merged hosts without a restart"
    );
    let saved = dir.store().load().expect("the host file reads");
    assert_eq!(saved.hosts().len(), 3);
    assert!(
        dir.path()
            .join(shellune_storage::SNAPSHOT_DIRECTORY)
            .is_dir(),
        "the previous files were copied aside first"
    );
    click(cx, "backup.import.done");
    assert_eq!(backup_stage(&view, cx), None);
}

#[gpui::test]
async fn a_replace_asks_a_second_time_and_then_takes_the_file_as_a_whole(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-replace");
    seed(
        &dir.store(),
        vec![stored_host("gamma", "10.0.0.3", 22, "root", None)],
    );
    let backup = dir.path().join("replace.json");
    write_backup(
        &backup,
        vec![
            stored_host("alpha", "10.0.0.1", 22, "root", None),
            stored_host("beta", "10.0.0.2", 22, "root", None),
        ],
        None,
        &[],
    );
    let (view, cx) = settings_view(cx, &dir);
    read_backup(&view, cx, &backup);

    click(cx, "backup.mode.1");
    let (hosts, ..) = cx
        .update(|_window, app| view.read(app).backup_preview_for_test())
        .expect("the preview is on screen");
    assert_eq!(
        (hosts.added, hosts.removed),
        (2, 1),
        "replace counts gamma as removed"
    );

    // The first press only asks.
    click(cx, "backup.import.apply");
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    assert!(cx.debug_bounds("backup.import.confirm").is_some());
    assert_eq!(
        host_names(&view, cx),
        vec!["gamma"],
        "nothing was written yet"
    );

    // Going back to merge drops the question, so choosing replace again asks again
    // rather than writing on the first press. (A drawn selector stays in the test
    // window's map, so the question is read from the state, not from its absence.)
    click(cx, "backup.mode.0");
    click(cx, "backup.mode.1");
    click(cx, "backup.import.apply");
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    assert_eq!(host_names(&view, cx), vec!["gamma"], "still asking");

    click(cx, "backup.import.apply");
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));
    assert_eq!(host_names(&view, cx), vec!["alpha", "beta"]);
    assert_eq!(dir.store().load().expect("reads").hosts().len(), 2);
}

#[gpui::test]
async fn a_wrong_passphrase_stays_on_the_question_and_changes_nothing(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-locked");
    seed(
        &dir.store(),
        vec![stored_host("gamma", "10.0.0.3", 22, "root", None)],
    );
    let hosts_file = dir.path().join(shellune_storage::FILE_NAME);
    let before = std::fs::read(&hosts_file).expect("the host file exists");
    let backup = dir.path().join("locked.json");
    let alpha = password_host("alpha", "10.0.0.1");
    let alpha_id = alpha.id();
    write_backup(
        &backup,
        vec![alpha],
        Some("right horse"),
        &[(alpha_id, "alpha-password")],
    );
    let (view, cx) = settings_view(cx, &dir);
    read_backup(&view, cx, &backup);
    assert_eq!(backup_stage(&view, cx), Some("import.locked"));

    type_into(cx, "backup.import.passphrase", "wrong horse");
    click(cx, "backup.import.unlock");
    assert_eq!(
        backup_stage(&view, cx),
        Some("import.locked"),
        "a wrong passphrase stays on the question"
    );
    let message = cx
        .update(|_window, app| view.read(app).backup_message_for_test())
        .expect("the reason is shown");
    assert_eq!(message, copy::ENGLISH_BACKUP.wrong_passphrase);
    assert!(cx.debug_bounds("backup.import.problem").is_some());
    assert_eq!(
        std::fs::read(&hosts_file).expect("the host file exists"),
        before,
        "nothing was written"
    );
    assert!(
        !dir.path()
            .join(shellune_storage::SNAPSHOT_DIRECTORY)
            .exists(),
        "not even a snapshot"
    );
    assert_eq!(host_names(&view, cx), vec!["gamma"]);

    // The right passphrase opens the preview, and applying it keeps the password here.
    type_into(cx, "backup.import.passphrase", "right horse");
    click(cx, "backup.import.unlock");
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    let (.., secrets, _) = cx
        .update(|_window, app| view.read(app).backup_preview_for_test())
        .expect("the preview is on screen");
    assert_eq!(secrets, 1);
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));
    // The imported password lands in this machine's vault, created for it, and
    // the credential store gets no `host-<uuid>` entry (R4).
    let secrets = cx.update(|_window, app| view.read(app).secrets_for_test());
    let vault = shellune_storage::VaultStore::at(dir.path())
        .open(
            &shellune_storage::UnsealSource::LocalMachine,
            secrets.as_ref(),
        )
        .expect("the import created the vault");
    assert_eq!(
        vault
            .host_secret(alpha_id)
            .map(shellune_core::SecretString::expose),
        Some("alpha-password")
    );
    assert_eq!(
        cx.update(|_window, app| view.read(app).saved_secret_for_test(alpha_id))
            .as_deref(),
        Some("alpha-password"),
        "the window reads it from the vault"
    );
    assert!(
        secrets
            .load_legacy_host(alpha_id)
            .expect("the store answers")
            .is_none(),
        "no host entry was written"
    );
    assert_eq!(host_names(&view, cx), vec!["alpha", "gamma"]);
}

#[gpui::test]
async fn a_damaged_or_newer_backup_is_refused_and_nothing_is_written(cx: &mut TestAppContext) {
    let dir = TempDir::new("backup-refused");
    seed(
        &dir.store(),
        vec![stored_host("gamma", "10.0.0.3", 22, "root", None)],
    );
    let hosts_file = dir.path().join(shellune_storage::FILE_NAME);
    let before = std::fs::read(&hosts_file).expect("the host file exists");
    let (view, cx) = settings_view(cx, &dir);

    let damaged = concat!(
        r#"{"format":"shellune-data","version":1,"created_unix":1,"#,
        r#""source_platform":"linux","source_app_version":"0.4.7"}"#
    );
    let future = shellune_storage::PORTABLE_VAULT_VERSION + 1;
    let cases = [
        (
            "not-json.json",
            "{ this is not json".to_string(),
            copy::ENGLISH_BACKUP.error_not_backup.to_string(),
        ),
        (
            "newer.json",
            format!(r#"{{"format":"shellune-data","version":{future}}}"#),
            format!("format {future}"),
        ),
        (
            "damaged.json",
            damaged.to_string(),
            copy::ENGLISH_BACKUP.error_corrupt.to_string(),
        ),
    ];
    for (name, content, expected) in &cases {
        let path = dir.path().join(name);
        std::fs::write(&path, content).expect("the test writes the file");
        read_backup(&view, cx, &path);
        assert_eq!(backup_stage(&view, cx), Some("import.refused"), "{name}");
        let message = cx
            .update(|_window, app| view.read(app).backup_message_for_test())
            .expect("the reason is shown");
        assert!(message.contains(expected), "{name}: {message}");
        assert!(cx.debug_bounds("backup.import.refused").is_some(), "{name}");
        click(cx, "backup.import.done");
        assert_eq!(backup_stage(&view, cx), None);
    }
    assert_eq!(std::fs::read(&hosts_file).expect("exists"), before);
    assert!(
        !dir.path()
            .join(shellune_storage::SNAPSHOT_DIRECTORY)
            .exists()
    );
    assert_eq!(host_names(&view, cx), vec!["gamma"]);
}

/// A full backup carries the encrypted vault under the sync passphrase, a
/// wrong passphrase opens nothing, and the restore brings the records and the
/// trust back without duplicates (R9).
#[gpui::test]
async fn a_vault_backup_round_trips_through_the_sync_passphrase(cx: &mut TestAppContext) {
    let source = TempDir::new("vault-backup-a");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_vault(&source, &secrets);
    let (view, cx) = vault_window(cx, &source, &secrets);

    // The export: the vault checkbox asks for a sync passphrase when none is
    // saved, and the export cannot start without one.
    click(cx, "settings.category.data");
    click(cx, "settings.backup.export");
    click(cx, "backup.export.vault");
    assert!(
        cx.debug_bounds("backup.export.vault.passphrase").is_some(),
        "a device without a saved passphrase is asked for one"
    );
    click(cx, "backup.export.save");
    assert!(
        !cx.did_prompt_for_new_path(),
        "no file is asked for while the passphrase is missing"
    );
    type_into(
        cx,
        "backup.export.vault.passphrase",
        "correct horse battery",
    );
    type_into(cx, "backup.export.vault.confirm", "correct horse battery");
    click(cx, "backup.export.save");
    assert!(cx.did_prompt_for_new_path());
    let target = source.path().join("vault-backup.json");
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_directory| Some(chosen));
    cx.run_until_parked();
    let (_, _, vault, _, _) = cx
        .update(|_window, app| view.read(app).export_report_for_test())
        .expect("the export wrote its report");
    assert!(vault, "the backup carries the encrypted vault");
    let text = std::fs::read_to_string(&target).expect("the backup was written");
    assert!(
        !text.contains("shared-secret-value"),
        "no secret in clear text"
    );
    let document = shellune_storage::ShelluneData::read(&target).expect("the backup reads");
    assert_eq!(
        document.version(),
        2,
        "a vault-carrying backup is version 2"
    );
    assert!(document.has_vault());
    assert!(
        !document.has_secrets(),
        "the version 1 password block did not travel with it"
    );
    assert!(
        document.shared().known_hosts().is_empty(),
        "a version 2 document carries no plaintext trust"
    );
    assert!(
        cx.update(|_window, app| view.read(app).saved_sync_passphrase_for_test().is_some()),
        "the passphrase set at the export is the saved sync passphrase"
    );

    // The restore: a version 2 backup asks for the passphrase, the wrong one
    // opens nothing, and the right one brings the vault back whole.
    let restore = TempDir::new("vault-backup-b");
    let restore_secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = vault_window(cx, &restore, &restore_secrets);
    cx.update(|_window, app| view.update(app, |view, cx| view.read_backup_for_test(&target, cx)));
    cx.run_until_parked();
    assert_eq!(
        backup_stage(&view, cx),
        Some("import.vault-locked"),
        "a version 2 backup asks for the sync passphrase"
    );
    type_into(cx, "backup.import.vault.passphrase", "not the passphrase");
    click(cx, "backup.import.vault.unlock");
    cx.run_until_parked();
    assert_eq!(
        backup_stage(&view, cx),
        Some("import.vault-locked"),
        "a wrong passphrase stays on the question"
    );
    type_into(
        cx,
        "backup.import.vault.passphrase",
        "correct horse battery",
    );
    click(cx, "backup.import.vault.unlock");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_vault_trust_for_test()),
        vec![("web.example.com".to_owned(), 22)],
        "the trust came back with the vault"
    );

    // Applying the same backup again creates no duplicates: the records keep
    // their identities, so the second restore lands on the same set (R9).
    drop(view);
    let (view, cx) = vault_window(cx, &restore, &restore_secrets);
    cx.update(|_window, app| view.update(app, |view, cx| view.read_backup_for_test(&target, cx)));
    cx.run_until_parked();
    type_into(
        cx,
        "backup.import.vault.passphrase",
        "correct horse battery",
    );
    click(cx, "backup.import.vault.unlock");
    cx.run_until_parked();
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_window, app| view.read(app).security_vault_trust_for_test())
            .len(),
        1,
        "a repeated restore makes no duplicate records"
    );
    let _ = view;
}

/// Replacing with a version 2 backup takes the backup's vault, but a host the
/// result still remembers whose password the backup has no record of keeps
/// this machine's password; a host the result drops leaves a tombstone (R4).
#[gpui::test]
async fn replacing_with_a_vault_backup_never_leaves_a_remembered_host_without_its_password(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("vault-backup-replace");
    let shared = password_host("shared", "10.0.0.1");
    let dropped = password_host("dropped", "10.0.0.2");
    let arriving = password_host("arriving", "10.0.0.3");
    let (shared_id, dropped_id, arriving_id) = (shared.id(), dropped.id(), arriving.id());
    seed(&dir.store(), vec![shared.clone(), dropped]);
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_host_secrets(
        &dir,
        secrets.as_ref(),
        &[
            (shared_id, "shared-password"),
            (dropped_id, "dropped-password"),
        ],
    );
    // The exporting machine had not migrated `shared` yet: its vault holds no
    // record of it, while the host still remembers its password.
    let mut backup_vault = shellune_storage::VaultContent::new();
    backup_vault.set_host_secret(
        arriving_id,
        shellune_core::SecretString::new("arriving-password"),
        "exporter",
    );
    let backup = dir.path().join("replace.json");
    write_vault_backup(
        &backup,
        vec![shared, arriving],
        &backup_vault,
        "correct horse",
    );
    let (view, cx) = vault_window(cx, &dir, &secrets);

    open_vault_backup(&view, cx, &backup, "correct horse");
    click(cx, "backup.mode.1");
    click(cx, "backup.import.apply");
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));
    assert_eq!(host_names(&view, cx), vec!["arriving", "shared"]);
    let vault = open_vault(&dir, &secrets);
    assert_eq!(
        vault
            .host_secret(shared_id)
            .map(shellune_core::SecretString::expose),
        Some("shared-password"),
        "the remembered host keeps the password the backup says nothing about"
    );
    assert_eq!(
        vault
            .host_secret(arriving_id)
            .map(shellune_core::SecretString::expose),
        Some("arriving-password")
    );
    assert_eq!(
        vault.host_secret_state(dropped_id),
        shellune_storage::HostSecretState::Tombstoned,
        "the host the backup replaced away leaves a tombstone, not an absence"
    );
}

/// Plain backup imports without a vault (`BackupVaultOutcome::NotInFile`) and
/// version 1 password backup imports (`apply_into_vault`) both tombstone AI
/// provider API keys removed or cleared by the import while preserving kept
/// providers' keys (R4, R5).
#[gpui::test]
async fn plain_and_v1_password_backup_imports_prune_and_preserve_ai_api_keys(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("backup-plain-and-v1-ai-prune");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());

    let mut local_book = shellune_core::AiProviderBook::new();
    let kept_id = local_book
        .create(
            "Kept Provider",
            shellune_core::AiProtocol::OpenAiCompatible,
            "https://kept.example.com/v1",
            "gpt-4o",
            false,
            true,
        )
        .expect("kept");
    let cleared_id = local_book
        .create(
            "Cleared Provider",
            shellune_core::AiProtocol::OpenAiCompatible,
            "https://cleared.example.com/v1",
            "gpt-4o-mini",
            false,
            true,
        )
        .expect("cleared");
    let dropped_id = local_book
        .create(
            "Dropped Provider",
            shellune_core::AiProtocol::Anthropic,
            "https://api.anthropic.com",
            "claude-sonnet-4-20250514",
            false,
            true,
        )
        .expect("dropped");
    seed_ai_providers_and_vault(
        &dir,
        secrets.as_ref(),
        &local_book,
        &[
            (kept_id, "sk-kept"),
            (cleared_id, "sk-cleared"),
            (dropped_id, "sk-dropped"),
        ],
    );

    let (view, cx) = vault_window(cx, &dir, &secrets);

    // 1. Plain backup Merge clearing `has_api_key` on `cleared_id` only.
    let mut merge_book = local_book.clone();
    merge_book.remove(kept_id);
    merge_book.remove(dropped_id);
    merge_book
        .set_has_api_key(cleared_id, false)
        .expect("clear has_api_key");
    let merge_plain = dir.path().join("merge-plain.json");
    write_plain_ai_backup(&merge_plain, merge_book);

    read_backup(&view, cx, &merge_plain);
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));

    let vault = open_vault(&dir, &secrets);
    assert_eq!(
        vault.ai_secret_state(cleared_id),
        shellune_storage::AiSecretState::Tombstoned,
        "plain Merge clearing has_api_key tombstones that provider's API key"
    );
    assert_eq!(
        vault
            .ai_secret(kept_id)
            .map(shellune_core::SecretString::expose),
        Some("sk-kept"),
        "untouched provider keeps its API key on plain Merge"
    );
    assert_eq!(
        vault
            .ai_secret(dropped_id)
            .map(shellune_core::SecretString::expose),
        Some("sk-dropped"),
        "untouched provider keeps its API key on plain Merge"
    );

    // 2. Plain backup Replace keeping only `kept_id` drops `dropped_id`.
    let mut replace_book = local_book.clone();
    replace_book.remove(cleared_id);
    replace_book.remove(dropped_id);
    let replace_plain = dir.path().join("replace-plain.json");
    write_plain_ai_backup(&replace_plain, replace_book);

    read_backup(&view, cx, &replace_plain);
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    click(cx, "backup.mode.1");
    click(cx, "backup.import.apply");
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));

    let vault = open_vault(&dir, &secrets);
    assert_eq!(
        vault.ai_secret_state(dropped_id),
        shellune_storage::AiSecretState::Tombstoned,
        "plain Replace tombstones removed AI provider's API key"
    );
    assert_eq!(
        vault
            .ai_secret(kept_id)
            .map(shellune_core::SecretString::expose),
        Some("sk-kept"),
        "kept provider retains its API key on plain Replace"
    );

    // 3. v1 backup with sealed host password (`apply_into_vault`) in Replace
    //    mode drops `kept_id` and tombstones its AI API key while importing the
    //    host password.
    let v1_host = password_host("v1-host", "10.0.2.1");
    let v1_host_id = v1_host.id();
    let v1_backup = dir.path().join("v1-replace.json");
    write_backup(
        &v1_backup,
        vec![v1_host],
        Some("right horse"),
        &[(v1_host_id, "v1-host-pw")],
    );

    read_backup(&view, cx, &v1_backup);
    assert_eq!(backup_stage(&view, cx), Some("import.locked"));
    type_into(cx, "backup.import.passphrase", "right horse");
    click(cx, "backup.import.unlock");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.preview"));
    click(cx, "backup.mode.1");
    click(cx, "backup.import.apply");
    click(cx, "backup.import.apply");
    cx.run_until_parked();
    assert_eq!(backup_stage(&view, cx), Some("import.applied"));

    let vault = open_vault(&dir, &secrets);
    assert_eq!(
        vault
            .host_secret(v1_host_id)
            .map(shellune_core::SecretString::expose),
        Some("v1-host-pw"),
        "v1 backup host password landed in the vault"
    );
    assert_eq!(
        vault.ai_secret_state(kept_id),
        shellune_storage::AiSecretState::Tombstoned,
        "v1 password backup Replace tombstones removed AI provider's API key"
    );
}

#[gpui::test]
async fn a_conflict_asks_and_cancel_keeps_both_sides(cx: &mut TestAppContext) {
    let server = shellune_sync::testing::WebDavServer::start(SYNC_USER, SYNC_PASSWORD);
    let (machine_a, machine_b) = (TempDir::new("conflict-a"), TempDir::new("conflict-b"));
    let (view, cx, _a) = conflicting_machines(cx, &server, &machine_a, &machine_b);
    assert!(
        sync_conflict_open(&view, cx),
        "both sides changed, so the window asks"
    );
    assert!(cx.debug_bounds("sync.conflict.dialog").is_some());
    assert_eq!(cloud_host_names(&server), vec!["alpha", "from-a"]);

    click(cx, "sync.conflict.cancel");
    assert!(!sync_conflict_open(&view, cx));
    assert_eq!(
        host_names(&view, cx),
        vec!["alpha"],
        "nothing local was replaced"
    );
    assert_eq!(
        cloud_host_names(&server),
        vec!["alpha", "from-a"],
        "nothing in the cloud was replaced"
    );
    assert_eq!(sync_marker(&view, cx), Some("conflict"));
    assert!(cx.debug_bounds("topbar.sync").is_some());

    // An automatic check does not ask again while the conflict is put away...
    after_poll(cx);
    assert!(!sync_conflict_open(&view, cx));
    // ...and the settings page asks again on request.
    click(cx, "settings.category.data");
    scroll_fully_into_view(cx, "settings.scroll", "settings.sync.conflict");
    click(cx, "settings.sync.conflict");
    assert!(sync_conflict_open(&view, cx));
    // Escape is the same as cancel.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!sync_conflict_open(&view, cx));
    assert_eq!(host_names(&view, cx), vec!["alpha"]);
    assert_eq!(cloud_host_names(&server), vec!["alpha", "from-a"]);
}

/// The vault half of a conflict is decided record by record: each row carries
/// its own choice, the apply stays inert until every one is answered, and a
/// dismissed question keeps the conflict (ADR-5, R8).
#[gpui::test]
async fn vault_conflicts_are_answered_one_by_one(cx: &mut TestAppContext) {
    let server = shellune_sync::testing::WebDavServer::start(SYNC_USER, SYNC_PASSWORD);
    let (machine_a, machine_b) = (
        TempDir::new("sync-vault-conflict-a"),
        TempDir::new("sync-vault-conflict-b"),
    );
    let credential = shellune_core::CredentialId::new();
    let fingerprint = |seed: u8| shellune_core::sha256_fingerprint(&[seed; 32]).unwrap();
    // One password and one accepted identity, both changed by whoever wrote last.
    let save = |dir: &TempDir, secrets: &shellune_storage::MemorySecrets, version, seed: u8| {
        let mut content = shellune_storage::VaultContent::new();
        content
            .insert_credential(shellune_storage::VaultCredentialRecord::new(
                shellune_core::CredentialMeta::new(
                    credential,
                    "Prod login".to_owned(),
                    Some("deploy".to_owned()),
                    shellune_core::VaultRecordVersion::new(version, format!("device-{seed}")),
                ),
                shellune_core::SecretString::new(format!("password-{seed}")),
            ))
            .unwrap();
        let mut trust = shellune_storage::HostTrust::new();
        let key = shellune_storage::HostKey::new(
            "ssh-ed25519",
            fingerprint(seed),
            format!("AAAAidentity{seed}"),
        )
        .unwrap();
        trust
            .accept("web.example.com", 22, &key, 1_700_000_000)
            .unwrap();
        content.set_trust(trust);
        shellune_storage::VaultStore::at(dir.path())
            .save_records(
                &content,
                &[],
                &[shellune_storage::UnsealSource::LocalMachine],
                shellune_storage::KdfParams::new(8, 1, 1).unwrap(),
                secrets,
            )
            .unwrap();
    };
    let machine = |dir: &TempDir| {
        let secrets = Arc::new(shellune_storage::MemorySecrets::new());
        configure_sync(dir, &secrets, &server, true);
        let service = shellune_sync::SyncService::new(
            shellune_storage::LocalData::at(dir.path()),
            shellune_storage::Platform::current(),
            secrets.clone(),
        )
        .with_kdf(shellune_storage::KdfParams::new(8, 1, 1).unwrap());
        (secrets, service)
    };
    let (secrets_a, a) = machine(&machine_a);
    let (secrets, b) = machine(&machine_b);
    save(&machine_a, &secrets_a, 1, 1);
    let _ = a.sync().expect("A uploads its vault");
    let _ = b.sync().expect("B takes it over");
    save(&machine_a, &secrets_a, 9, 2);
    let _ = a.sync().expect("A uploads its change");
    save(&machine_b, &secrets, 9, 3);
    // What B's vault holds: the password and the identity of the server.
    let held = || {
        let content = shellune_storage::VaultStore::at(machine_b.path())
            .open(
                &shellune_storage::UnsealSource::LocalMachine,
                secrets.as_ref(),
            )
            .expect("B's vault opens");
        (
            content
                .credential(credential)
                .and_then(|record| record.secret())
                .map(|secret| secret.expose().to_owned()),
            content
                .trust()
                .entry("web.example.com", 22)
                .map(|entry| entry.fingerprint().to_owned()),
        )
    };
    let (view, cx) = sync_window(cx, &machine_b, &secrets, Destination::Settings);
    assert!(sync_conflict_open(&view, cx));
    assert!(
        cx.debug_bounds("sync.vault.conflict.row.0").is_some(),
        "the record's row is drawn"
    );
    assert!(
        cx.debug_bounds("sync.vault.conflict.row.1").is_some(),
        "the trusted identity's row is drawn"
    );

    // Half an answer applies nothing: the question stays as it was.
    click(cx, "sync.vault.conflict.local.0");
    click(cx, "sync.vault.conflict.apply");
    cx.run_until_parked();
    assert!(
        sync_conflict_open(&view, cx),
        "a conflict with an open record applies nothing"
    );
    assert_eq!(held(), (Some("password-3".into()), Some(fingerprint(3))));

    // The trust row names both fingerprints in full, and answering it lets
    // the choices go.
    click(cx, "sync.vault.conflict.remote.1");
    click(cx, "sync.vault.conflict.apply");
    cx.run_until_parked();
    assert!(
        !sync_conflict_open(&view, cx),
        "the answered choices leave the question"
    );
    assert_eq!(
        held(),
        (Some("password-3".into()), Some(fingerprint(2))),
        "this computer's password stays and the cloud's identity is taken over"
    );
}

/// Closing the window while a sync holds the window's saves back (R8): a save the
/// window already showed must reach the disk before the window goes. The close waits
/// for the job, the held edits - a new host with a remembered password among them -
/// are written when it ends, and only then is the window removed, so the password in
/// the vault belongs to a host that is saved.
#[gpui::test]
async fn closing_while_saves_are_held_writes_them_before_the_window_goes(cx: &mut TestAppContext) {
    let server = shellune_sync::testing::WebDavServer::start(SYNC_USER, SYNC_PASSWORD);
    let dir = TempDir::new("close-held");
    seed(
        &dir.store(),
        vec![stored_host("alpha", "10.0.0.1", 22, "root", None)],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    configure_sync(&dir, &secrets, &server, true);
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    assert_eq!(cloud_host_names(&server), vec!["alpha"]);
    let alpha = first_host_id(&view, cx);

    // A check runs; its end is held, so the window's saves are held back.
    hold_sync_finish(&view, cx);
    after_poll(cx);
    assert!(sync_finish_held(&view, cx));
    assert!(data_writes_held(&view, cx));
    assert!(
        request_real_close(cx, &view),
        "with nothing held back a close does not wait"
    );
    assert!(!exit_waiting(&view, cx));

    // The window saves a favourite and a new host with a password meanwhile.
    // The password waits for the sync: a vault job never runs beside one (R4).
    toggle_favorite(&view, cx, alpha);
    fill_new_host(cx);
    click(cx, "hosts.editor.tab.auth");
    click(cx, "hosts.auth.remote.method.password");
    type_into(cx, "hosts.field.secret", "s3cret-pass");
    click(cx, "hosts.save");
    cx.run_until_parked();
    assert!(
        cx.update(|_window, app| view.read(app).host_form_save_pending()),
        "the form save waits for the sync"
    );
    assert_eq!(
        names_on_disk(&dir),
        vec!["alpha"],
        "the saves are held back"
    );
    assert!(
        host_entry_accesses(&secrets).is_empty(),
        "and nothing goes to the credential store (R1)"
    );

    // The close waits for the sync instead of dropping what is held.
    assert!(!request_real_close(cx, &view), "the close waits");
    assert!(exit_waiting(&view, cx));
    assert!(
        cx.update(|_window, app| view.read(app).toast_titles())
            .iter()
            .any(|title| title == copy::ENGLISH_SYNC.exit_waits),
        "the wait is explained"
    );
    assert!(!request_real_close(cx, &view), "asking again still waits");
    assert_eq!(names_on_disk(&dir), vec!["alpha"]);
    assert_eq!(cx.windows().len(), 1);

    // The job ends: the held edits are written, then the window goes.
    release_sync_finish(&view, cx);
    cx.run_until_parked();
    assert_eq!(names_on_disk(&dir), vec!["alpha", "box"]);
    let on_disk = dir.store().load().expect("reads");
    assert!(on_disk.is_favorite(alpha), "the favourite reached the disk");
    let added = on_disk
        .hosts()
        .iter()
        .find(|host| host.name() == "box")
        .map(shellune_core::HostConfig::id)
        .expect("the new host is saved");
    assert_eq!(
        open_vault(&dir, &secrets)
            .host_secret(added)
            .map(shellune_core::SecretString::expose),
        Some("s3cret-pass"),
        "the password in the vault belongs to a saved host"
    );
    assert!(
        host_entry_accesses(&secrets).is_empty(),
        "no old entry was touched (R1)"
    );
    assert!(
        cx.windows().is_empty(),
        "the window closed once they were written"
    );
}

/// When the files cannot be read after the writer, the held edits are not written
/// whole over them (that could drop what the writer put there): the files stay as
/// they are, the user is told which changes to make again, and a close that waited
/// for those saves is called off so the notice can be read.
#[gpui::test]
async fn held_saves_are_not_written_over_files_that_cannot_be_read(cx: &mut TestAppContext) {
    let server = shellune_sync::testing::WebDavServer::start(SYNC_USER, SYNC_PASSWORD);
    let dir = TempDir::new("held-unreadable");
    seed(
        &dir.store(),
        vec![stored_host("alpha", "10.0.0.1", 22, "root", None)],
    );
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    configure_sync(&dir, &secrets, &server, true);
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let alpha = first_host_id(&view, cx);

    hold_sync_finish(&view, cx);
    after_poll(cx);
    assert!(sync_finish_held(&view, cx));
    toggle_favorite(&view, cx, alpha);
    assert!(!request_real_close(cx, &view), "the close waits");

    // Something leaves the host file unreadable before the window takes the job in.
    let path = dir.path().join(shellune_storage::FILE_NAME);
    std::fs::write(&path, "{ not json").expect("written");
    release_sync_finish(&view, cx);

    assert_eq!(
        std::fs::read_to_string(&path).expect("reads"),
        "{ not json",
        "the window's copy was not written over the file"
    );
    assert!(!data_writes_held(&view, cx));
    assert!(!exit_waiting(&view, cx), "the close was called off");
    assert_eq!(cx.windows().len(), 1, "the window stays");
    let titles = cx.update(|_window, app| view.read(app).toast_titles());
    for expected in [
        copy::ENGLISH_SYNC.held_dropped,
        copy::ENGLISH_SYNC.held_failed,
        copy::ENGLISH_SYNC.exit_stopped,
    ] {
        assert!(
            titles.iter().any(|title| title == expected),
            "{expected:?} in {titles:?}"
        );
    }
    assert!(
        !cx.update(|_window, app| view.read(app).book().is_favorite(alpha)),
        "the window shows what is on disk, not the edit that was not kept"
    );
}
