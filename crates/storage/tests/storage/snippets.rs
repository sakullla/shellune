//! Saved-command JSON/text import and export, and duplicate skipping.

use shellune_core::{GroupPath, SnippetBook, SnippetSendMode};
use shellune_storage::{
    SnippetExportFormat, export_snippets_json, export_snippets_text, export_snippets_to_path,
    import_snippets, import_snippets_from_path,
};

#[test]
fn snippet_export_round_trips_metadata_and_import_skips_duplicate_commands() {
    let mut book = SnippetBook::new();
    let deploy = book
        .create("deploy", "echo one\necho two")
        .expect("deploy snippet");
    let folder = GroupPath::parse("Prod/Deploy").expect("folder");
    book.set_labels(deploy, ["ops"], Some(folder.clone()))
        .expect("labels");
    book.set_send_options(deploy, SnippetSendMode::LineByLine, Some(150))
        .expect("send options");
    book.set_shortcut(deploy, Some("alt-d")).expect("shortcut");
    book.create("disk", "df -h").expect("disk snippet");

    let json = export_snippets_json(&book).expect("json export");
    assert!(json.contains("\"version\": 4"), "{json}");
    assert!(json.contains("\"shortcut\": \"alt-d\""), "{json}");
    assert!(json.contains("\"send_mode\": \"line_by_line\""), "{json}");
    assert!(json.contains("\"line_delay_ms\": 150"), "{json}");
    assert!(json.contains("\"folder\": \"Prod/Deploy\""), "{json}");

    let (imported, report) = import_snippets(&SnippetBook::new(), &json).expect("json import");
    assert_eq!(report.imported, 2);
    assert_eq!(report.skipped, 0);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let restored = imported
        .snippets()
        .iter()
        .find(|snippet| snippet.name() == "deploy")
        .expect("deploy restored");
    assert_ne!(restored.id(), deploy);
    assert_eq!(restored.body(), "echo one\necho two");
    assert_eq!(restored.tags(), ["ops"]);
    assert_eq!(restored.folder(), Some(&folder));
    assert_eq!(restored.send_mode(), SnippetSendMode::LineByLine);
    assert_eq!(restored.line_delay_ms(), 150);
    assert_eq!(restored.shortcut(), Some("alt-d"));

    let (again, report) = import_snippets(&imported, &json).expect("repeat import");
    assert_eq!(report.imported, 0);
    assert_eq!(report.skipped, 2);
    assert_eq!(again, imported);

    let text = export_snippets_text(&imported);
    assert_eq!(text, "echo one\necho two\ndf -h\n");
    let (merged, report) =
        import_snippets(&imported, "df -h\r\n  ls -la  \nls -la\n").expect("text import");
    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped, 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(merged.len(), 3);
    assert!(
        merged
            .snippets()
            .iter()
            .any(|snippet| snippet.body() == "ls -la")
    );

    let root = std::env::temp_dir().join(format!(
        "shellune-snippets-io-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("scratch directory");
    let json_path = root.join("snippets.json");
    export_snippets_to_path(&book, &json_path, SnippetExportFormat::Json).expect("write json");
    let disk_text = std::fs::read_to_string(&json_path).expect("saved json");
    assert!(disk_text.contains("\"shortcut\": \"alt-d\""));
    let (from_disk, report) =
        import_snippets_from_path(&SnippetBook::new(), &json_path).expect("read json");
    assert_eq!(report.imported, 2);
    assert_eq!(from_disk.len(), 2);

    let text_path = root.join("snippets.txt");
    export_snippets_to_path(&imported, &text_path, SnippetExportFormat::Text).expect("write text");
    assert_eq!(
        std::fs::read_to_string(&text_path).expect("saved text"),
        "echo one\necho two\ndf -h\n"
    );
    assert!(import_snippets(&book, "{ not json").is_err());
    assert_eq!(book.len(), 2, "a refused import changes nothing");
    let _ = std::fs::remove_dir_all(root);
}
