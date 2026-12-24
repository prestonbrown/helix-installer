// SPDX-License-Identifier: GPL-3.0-or-later

//! The `manifest-lint --verify-list` mode the publish workflow uses to prove its signatures are
//! ones the app accepts.

use helix_installer_core::keys::{manifest_location, DEFAULT_MANIFEST_URL};
use std::path::Path;
use std::process::Command;

#[path = "support/printer_list.rs"]
mod printer_list;
use printer_list::{list_keys, sign_db, sign_list, write_signed};

/// Runs `--verify-list` on `file` with the test keys, written beside it.
fn verify(file: &Path) -> std::process::Output {
    let dir = file.parent().unwrap();
    let keys = list_keys();
    std::fs::write(dir.join("minisign.pub"), &*keys.minisign).unwrap();
    std::fs::write(dir.join("pq.pub"), &*keys.pq).unwrap();
    Command::new(env!("CARGO_BIN_EXE_manifest-lint"))
        .arg("--verify-list")
        .arg(file)
        .arg("--pubkey")
        .arg(dir.join("minisign.pub"))
        .arg("--pq-pubkey")
        .arg(dir.join("pq.pub"))
        .output()
        .unwrap()
}

#[test]
fn verify_list_accepts_each_signed_file_under_its_own_name_only() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("manifest.json");
    let db = dir.path().join("printer_database.json");
    let bytes = b"{}";
    write_signed(&list, bytes, sign_list(bytes));
    write_signed(&db, bytes, sign_db(bytes));
    assert!(verify(&list).status.success());
    assert!(verify(&db).status.success());

    write_signed(&list, bytes, sign_db(bytes));
    assert!(!verify(&list).status.success());
    write_signed(&list, b"{ }", sign_list(bytes));
    assert!(!verify(&list).status.success());
    let other = dir.path().join("other.json");
    write_signed(&other, bytes, sign_list(bytes));
    assert!(!verify(&other).status.success());
}

#[test]
fn verify_list_without_keys_uses_the_built_in_ones() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("manifest.json");
    write_signed(&list, b"{}", sign_list(b"{}"));
    let out = Command::new(env!("CARGO_BIN_EXE_manifest-lint"))
        .arg("--verify-list")
        .arg(&list)
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn manifest_location_defaults_to_the_published_list_and_honours_an_override() {
    assert_eq!(
        DEFAULT_MANIFEST_URL,
        "https://releases.helixscreen.org/installer/manifest.json"
    );
    assert_eq!(manifest_location(None), DEFAULT_MANIFEST_URL);
    assert_eq!(manifest_location(Some(String::new())), DEFAULT_MANIFEST_URL);
    assert_eq!(manifest_location(Some("/tmp/m.json".into())), "/tmp/m.json");
}
