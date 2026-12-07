//! Importing other clients' sessions end to end: files on disk, the preview, the
//! review against saved hosts, and the transaction that writes them (R4).

use std::path::{Path, PathBuf};

use shellune_core::{ConnectionRecord, GroupPath, ProtocolKind};
use shellune_storage::{
    Duplicate, ForwardStore, GroupStore, HostStore, ImportClient, ImportPreview, ImportReview,
    ImportTransaction, SourceLocation, SourcePreview,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "shellune-import-sources-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(&path, bytes).expect("written");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn utf16le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

fn data_files(root: &Path) -> Vec<Option<Vec<u8>>> {
    ["hosts.json", "groups.json", "forwards.json"]
        .iter()
        .map(|file| std::fs::read(root.join(file)).ok())
        .collect()
}

/// Imports everything the review chose and returns what is now saved.
fn import_all(root: &Path, preview: SourcePreview) -> (usize, Vec<ConnectionRecord>) {
    let mut transaction = ImportTransaction::begin(root).expect("begins");
    let review = ImportReview::new(preview, transaction.hosts());
    let plan = review.plan(transaction.hosts(), transaction.groups());
    let count = transaction.apply_client_plan(&plan).expect("applies");
    transaction.commit().expect("commits");
    let saved = HostStore::at(root).load().expect("loads").records();
    (count, saved)
}

#[test]
fn a_putty_export_is_imported_with_its_ports_users_and_protocols() {
    let source = TempDir::new("putty-src");
    let data = TempDir::new("putty-data");
    let reg = "Windows Registry Editor Version 5.00\r\n\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\db%20primary]\r\n\
\"HostName\"=\"db1.example.com\"\r\n\
\"PortNumber\"=dword:00000d3d\r\n\
\"Protocol\"=\"ssh\"\r\n\
\"UserName\"=\"postgres\"\r\n\
\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\router]\r\n\
\"HostName\"=\"192.168.0.1\"\r\n\
\"PortNumber\"=dword:00000017\r\n\
\"Protocol\"=\"telnet\"\r\n\
\r\n\
[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\raw]\r\n\
\"HostName\"=\"10.0.0.1\"\r\n\
\"Protocol\"=\"raw\"\r\n";
    let path = source.write("putty.reg", &utf16le(reg));
    let preview = SourcePreview::read(ImportClient::Putty, &path).expect("reads");
    assert_eq!(preview.client(), ImportClient::Putty);
    assert_eq!(preview.skipped().len(), 1);

    let (count, saved) = import_all(data.path(), preview);
    assert_eq!(count, 2);
    let db = saved
        .iter()
        .find_map(|record| record.as_ssh().filter(|host| host.name() == "db primary"))
        .expect("the SSH host is saved");
    assert_eq!(db.address(), "db1.example.com");
    assert_eq!(db.port().get(), 3389);
    assert_eq!(db.user(), "postgres");
    assert!(
        saved
            .iter()
            .any(|record| record.protocol() == ProtocolKind::Telnet && record.name() == "router")
    );
}

#[test]
fn an_xshell_directory_maps_folders_to_groups() {
    let source = TempDir::new("xshell-src");
    let data = TempDir::new("xshell-data");
    source.write(
        "Prod/Web/web-1.xsh",
        &utf16le("[CONNECTION]\r\nHost=10.0.1.1\r\nPort=22\r\nProtocol=SSH\r\n[CONNECTION:AUTHENTICATION]\r\nUserName=deploy\r\nPassword=ENCRYPTED\r\n"),
    );
    source.write("lab.xsh", b"[CONNECTION]\nHost=10.0.9.9\nProtocol=TELNET\n");
    source.write("readme.txt", b"not a session");
    let preview = SourcePreview::read(ImportClient::Xshell, source.path()).expect("reads");
    let names: Vec<&str> = preview.candidates().iter().map(|c| c.name()).collect();
    assert_eq!(names, ["web-1", "lab"]);
    assert!(preview.candidates()[0].credential_dropped());

    let (_, saved) = import_all(data.path(), preview);
    let web = saved
        .iter()
        .find(|record| record.name() == "web-1")
        .expect("saved");
    assert_eq!(web.group_text().as_deref(), Some("Prod/Web"));
    let groups = GroupStore::at(data.path()).load().expect("loads");
    assert!(groups.contains(&GroupPath::parse("Prod/Web").expect("path")));
    let text = std::fs::read_to_string(data.path().join("hosts.json")).expect("read");
    assert!(!text.contains("ENCRYPTED"));
}

#[test]
fn a_mobaxterm_file_maps_subrep_folders() {
    let source = TempDir::new("moba-src");
    let data = TempDir::new("moba-data");
    let path = source.write(
        "export.mxtsessions",
        b"[Bookmarks]\r\nSubRep=\r\nImgNum=42\r\n\r\n[Bookmarks_1]\r\nSubRep=Clients\\Acme\r\nImgNum=41\r\nacme-ssh=#109#0%203.0.113.5%2022%acme%%-1%-1%%%%%0%0%0%%%-1%0%0%0%%1080%%0%0%1#MobaFont%10#0# #-1\r\nacme-rdp=#91#4%203.0.113.6%3389%admin%%-1%0#MobaFont#0# #-1\r\nacme-ftp=#130#6%203.0.113.7%21%%#MobaFont#0# #-1\r\n",
    );
    let preview = SourcePreview::read(ImportClient::MobaXterm, &path).expect("reads");
    assert_eq!(preview.candidates().len(), 2);
    assert!(preview.skipped()[0].reason().contains("FTP"));
    let (count, saved) = import_all(data.path(), preview);
    assert_eq!(count, 2);
    assert!(
        saved
            .iter()
            .all(|record| record.group_text().as_deref() == Some("Clients/Acme"))
    );
}

#[test]
fn a_securecrt_session_directory_skips_folder_data_and_the_default() {
    let source = TempDir::new("crt-src");
    let data = TempDir::new("crt-data");
    source.write(
        "Default.ini",
        b"S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=\r\n",
    );
    source.write("__FolderData__.ini", b"Z:\"Folder List\"=00000000\r\n");
    source.write("Core/__FolderData__.ini", b"Z:\"Folder List\"=00000000\r\n");
    source.write(
        "Core/gw.ini",
        b"S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=gw.example\r\nS:\"Username\"=net\r\nD:\"[SSH2] Port\"=00000016\r\nS:\"Password V2\"=02:abcdef\r\n",
    );
    let preview = SourcePreview::read(ImportClient::SecureCrt, source.path()).expect("reads");
    let [gw] = preview.candidates() else {
        panic!("one session: {:?}", preview.candidates());
    };
    assert_eq!(gw.target(), "net@gw.example:22");
    assert_eq!(gw.group().map(ToString::to_string).as_deref(), Some("Core"));
    let (count, _) = import_all(data.path(), preview);
    assert_eq!(count, 1);
}

/// Makes `link` a directory link to `target`: a symbolic link, or on Windows
/// without the right to create one, a junction. Returns whether it worked.
fn link_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|output| output.status.success())
            && link.exists()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        false
    }
}

#[test]
fn a_session_folder_that_links_back_to_its_parent_is_read_once() {
    for (client, file, body) in [
        (
            ImportClient::Xshell,
            "Prod/web.xsh",
            &b"[CONNECTION]\nHost=10.0.1.1\nProtocol=SSH\n[CONNECTION:AUTHENTICATION]\nUserName=ops\n"[..],
        ),
        (
            ImportClient::SecureCrt,
            "Prod/web.ini",
            &b"S:\"Protocol Name\"=SSH2\nS:\"Hostname\"=10.0.1.1\nS:\"Username\"=ops\n"[..],
        ),
    ] {
        let source = TempDir::new("loop-src");
        source.write(file, body);
        let link = source.path().join("Prod").join("back");
        if !link_dir(source.path(), &link) {
            eprintln!("skipped: this system cannot create a directory link");
            return;
        }
        let preview = SourcePreview::read(client, source.path()).expect("reads");
        let names: Vec<&str> = preview.candidates().iter().map(|c| c.name()).collect();
        assert_eq!(names, ["web"], "{client}");
        let _ = std::fs::remove_file(&link).or_else(|_| std::fs::remove_dir(&link));
    }
}

#[test]
fn a_csv_import_run_twice_adds_nothing_the_second_time() {
    let source = TempDir::new("csv-src");
    let data = TempDir::new("csv-data");
    let path = source.write(
        "hosts.csv",
        shellune_storage::import::csv::CSV_TEMPLATE.as_bytes(),
    );
    let preview = SourcePreview::read(ImportClient::Csv, &path).expect("reads");
    let (count, _) = import_all(data.path(), preview.clone());
    assert_eq!(count, 5);

    let transaction = ImportTransaction::begin(data.path()).expect("begins");
    let review = ImportReview::new(preview, transaction.hosts());
    assert_eq!(review.selected_count(), 0);
    assert!(
        review
            .rows()
            .iter()
            .all(|row| matches!(row.duplicate(), Some(Duplicate::Name { .. })))
    );
}

#[test]
fn a_damaged_file_names_its_source_and_line_and_changes_nothing() {
    let source = TempDir::new("bad-src");
    let data = TempDir::new("bad-data");
    HostStore::at(data.path())
        .save(&shellune_storage::HostBook::new())
        .expect("saved");
    let before = data_files(data.path());

    let path = source.write(
        "hosts.csv",
        b"name,host,port\nok,10.0.0.1,22\nbad,10.0.0.2,notaport\n",
    );
    let error = SourcePreview::read(ImportClient::Csv, &path).expect_err("refused");
    assert_eq!(error.client(), ImportClient::Csv);
    assert!(error.origin().ends_with("hosts.csv"));
    assert_eq!(
        error.location(),
        Some(&SourceLocation::Field { line: 3, column: 3 })
    );

    let path = source.write("broken.xsh", &[0xFF, 0xFE, 0x41]);
    let error = SourcePreview::read(ImportClient::Xshell, &path).expect_err("refused");
    assert!(matches!(error.location(), Some(SourceLocation::Line(1))));

    let path = source.write("crt.xml", b"<VanDyke><key name=\"Sessions\"></VanDyke>");
    assert!(SourcePreview::read(ImportClient::SecureCrt, &path).is_err());

    assert_eq!(data_files(data.path()), before);
}

#[test]
fn an_ssh_config_plan_goes_through_the_same_transaction() {
    let data = TempDir::new("ssh-data");
    let mut transaction = ImportTransaction::begin(data.path()).expect("begins");
    let preview = ImportPreview::from_text(
        "config",
        "Host bastion\n  HostName 198.51.100.1\n  User jump\n\nHost app\n  HostName 10.1.0.5\n  User deploy\n  ProxyJump bastion\n  LocalForward 5432 localhost:5432\n",
    )
    .expect("parses");
    let plan = preview.plan(transaction.hosts());
    let applied = transaction.apply_ssh_plan(&plan).expect("applies");
    assert_eq!(applied.hosts, 2);
    assert_eq!(applied.forwards, 1);
    let outcome = transaction.commit().expect("commits");
    assert_eq!(outcome.files_written, ["hosts.json", "forwards.json"]);

    let hosts = HostStore::at(data.path()).load().expect("loads");
    assert_eq!(hosts.hosts().len(), 2);
    let forwards = ForwardStore::at(data.path()).load().expect("loads");
    assert_eq!(forwards.rules().len(), 1);
}
