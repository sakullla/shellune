//! Importing other clients' sessions end to end: files on disk, the preview, the
//! review against saved hosts, and the transaction that writes them (R4).

use std::path::{Path, PathBuf};

use shellune_core::ConnectionRecord;
use shellune_storage::{HostStore, ImportClient, ImportReview, ImportTransaction, SourcePreview};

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

/// The client, the file it is read from, its bytes, and the saved target and group.
type Case = (
    ImportClient,
    &'static str,
    Vec<u8>,
    &'static str,
    Option<&'static str>,
);

#[test]
fn every_client_import_keeps_the_connection_and_never_the_password() {
    let cases: [Case; 5] = [
        (
            ImportClient::Putty,
            "putty.reg",
            utf16le(
                "Windows Registry Editor Version 5.00\r\n\r\n\
                 [HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\db%20primary]\r\n\
                 \"HostName\"=\"db1.example.com\"\r\n\
                 \"PortNumber\"=dword:00000d3d\r\n\
                 \"Protocol\"=\"ssh\"\r\n\
                 \"UserName\"=\"postgres\"\r\n\
                 \"ProxyPassword\"=\"hunter2\"\r\n",
            ),
            "postgres@db1.example.com:3389",
            None,
        ),
        (
            ImportClient::Xshell,
            "Prod/Web/web-1.xsh",
            utf16le(
                "[CONNECTION]\r\nHost=10.0.1.1\r\nPort=22\r\nProtocol=SSH\r\n\
                 [CONNECTION:AUTHENTICATION]\r\nUserName=deploy\r\nPassword=hunter2\r\n",
            ),
            "deploy@10.0.1.1:22",
            Some("Prod/Web"),
        ),
        (
            ImportClient::MobaXterm,
            "export.mxtsessions",
            b"[Bookmarks_1]\r\nSubRep=Clients\\Acme\r\nImgNum=41\r\nacme-ssh=#109#0%203.0.113.5%2022%acme%%-1%-1%%%%%0%0%0%%%-1%0%0%0%%1080%%0%0%1#MobaFont%10#0# #-1\r\n".to_vec(),
            "acme@203.0.113.5:2022",
            Some("Clients/Acme"),
        ),
        (
            ImportClient::SecureCrt,
            "Core/gw.ini",
            b"S:\"Protocol Name\"=SSH2\r\nS:\"Hostname\"=gw.example\r\nS:\"Username\"=net\r\nD:\"[SSH2] Port\"=00000016\r\nS:\"Password V2\"=02:hunter2\r\n".to_vec(),
            "net@gw.example:22",
            Some("Core"),
        ),
        (
            ImportClient::Csv,
            "hosts.csv",
            b"name,host,port,user,password\nok,10.0.0.1,2200,ops,hunter2\n".to_vec(),
            "ops@10.0.0.1:2200",
            None,
        ),
    ];

    let mut failures = Vec::new();
    for (client, file, bytes, target, group) in cases {
        let source = TempDir::new("table-src");
        let data = TempDir::new("table-data");
        let written = source.write(file, &bytes);
        // Xshell and SecureCRT keep one file per session below a folder.
        let origin = if file.contains('/') {
            source.path()
        } else {
            &written
        };
        let preview = match SourcePreview::read(client, origin) {
            Ok(preview) => preview,
            Err(error) => {
                failures.push(format!("{client}: not read: {error}"));
                continue;
            }
        };
        let (_, saved) = import_all(data.path(), preview.clone());
        let found: Vec<_> = saved
            .iter()
            .filter_map(ConnectionRecord::as_ssh)
            .map(|host| (host.target(), host.group_text()))
            .collect();
        if found != [(target.to_owned(), group.map(str::to_owned))] {
            failures.push(format!("{client}: saved {found:?}"));
        }
        let text = std::fs::read_to_string(data.path().join("hosts.json")).expect("saved");
        if text.contains("hunter2") {
            failures.push(format!("{client}: the password reached hosts.json"));
        }
        // A second run of the same import must not offer the same session again.
        let transaction = ImportTransaction::begin(data.path()).expect("begins");
        let again = ImportReview::new(preview, transaction.hosts()).selected_count();
        if again != 0 {
            failures.push(format!("{client}: a second import would add {again}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
