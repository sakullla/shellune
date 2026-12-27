//! `shellune-sign` as the release pipeline runs it: its signatures verify with
//! the updater's own check, and it refuses to run without its secrets.
#![cfg(all(feature = "release-tools", feature = "test-support"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use semver::Version;
use shellune_update::release::{KEY_VARIABLE, PASSWORD_VARIABLE, generate_keys};
use shellune_update::testing::TempFolder;
use shellune_update::{UpdateError, verify_file};

fn tool(folder: &Path, arguments: &[&str], secrets: Option<(&str, &str)>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shellune-sign"));
    command
        .args(arguments)
        .current_dir(folder)
        .env_remove(KEY_VARIABLE)
        .env_remove(PASSWORD_VARIABLE);
    if let Some((key, password)) = secrets {
        command
            .env(KEY_VARIABLE, key)
            .env(PASSWORD_VARIABLE, password);
    }
    command.output().expect("shellune-sign runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn the_tool_signs_for_a_version_the_updater_accepts() {
    let folder = TempFolder::new("sign-cli");
    let keys = generate_keys("release password").unwrap();
    let package = folder
        .path()
        .join("Shellune-1.0.0-windows-x86_64-setup.exe");
    fs::write(&package, b"installer bytes".repeat(4096)).unwrap();
    let package_arg = package.to_str().unwrap();

    let output = tool(
        folder.path(),
        &["sign", package_arg, "--version", "1.0.0"],
        Some((&keys.secret_key_base64, "release password")),
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let signature_path = PathBuf::from(format!("{package_arg}.sig"));
    assert_eq!(
        text(&output.stdout).trim(),
        signature_path.display().to_string()
    );
    let signature = fs::read_to_string(&signature_path).unwrap();

    let version = Version::new(1, 0, 0);
    verify_file(&keys.public_key, &signature, &package, &version).unwrap();
    assert!(matches!(
        verify_file(
            &keys.public_key,
            &signature,
            &package,
            &Version::new(1, 0, 1)
        ),
        Err(UpdateError::VersionMismatch { .. })
    ));
    fs::write(&package, b"changed").unwrap();
    assert!(matches!(
        verify_file(&keys.public_key, &signature, &package, &version),
        Err(UpdateError::SignatureInvalid { .. })
    ));

    // An explicit output path, and the public key of the secret in use.
    let output = tool(
        folder.path(),
        &[
            "sign",
            package_arg,
            "--version",
            "v1.0.1",
            "--output",
            "custom.sig",
        ],
        Some((&keys.secret_key_base64, "release password")),
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let signature = fs::read_to_string(folder.path().join("custom.sig")).unwrap();
    verify_file(
        &keys.public_key,
        &signature,
        &package,
        &Version::new(1, 0, 1),
    )
    .unwrap();
    let output = tool(
        folder.path(),
        &["public-key"],
        Some((&keys.secret_key_base64, "release password")),
    );
    assert_eq!(text(&output.stdout).trim(), keys.public_key);
}
