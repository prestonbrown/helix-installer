// SPDX-License-Identifier: GPL-3.0-or-later

//! The printer list, printer database and installer updates signed the way the publish workflow signs them, with
//! test keys (`fixtures/test_key.*` and a seeded post-quantum pair, never the real ones).

#![allow(dead_code)]

use base64::prelude::{Engine, BASE64_STANDARD};
use helix_installer_core::keys::ListKeys;
use helix_installer_core::manifest_sig::signatures_location;
use pq_test_key::PqTestKey;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub static PQ_KEY: LazyLock<PqTestKey> = LazyLock::new(|| PqTestKey::new(2));

pub const CONTEXT: &[u8] = b"helixscreen-installer-list-v1";
pub const APP_CONTEXT: &[u8] = b"helixscreen-installer-app-v1";

/// When `sign_list` and `sign_db` say they signed.
pub const SIGNED_AT: u64 = 1_700_000_000;

/// A file in this crate's `tests/fixtures`; the app's tests include this module too.
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures")
        .join(name)
}

/// The text of the test minisign `.pub` file.
pub fn minisign_pub() -> String {
    std::fs::read_to_string(fixture("test_key.pub")).unwrap()
}

/// `text` as Tauri's updater takes keys and signatures.
pub fn base64_text(text: &str) -> String {
    BASE64_STANDARD.encode(text)
}

pub fn list_keys() -> ListKeys {
    ListKeys {
        minisign: minisign_pub().into(),
        pq: PQ_KEY.public_text().into(),
    }
}

/// The Ed25519 half: a `.minisig` file over `bytes` and `comment`.
pub fn minisig(bytes: &[u8], comment: &str) -> String {
    let text = std::fs::read_to_string(fixture("test_key.sec")).unwrap();
    let sk = minisign::SecretKeyBox::from_string(&text)
        .unwrap()
        .into_unencrypted_secret_key()
        .unwrap();
    minisign::sign(None, &sk, Cursor::new(bytes), Some(comment), None)
        .unwrap()
        .into_string()
}

/// The signatures file over `bytes` and `comment`.
pub fn sign_with_comment(bytes: &[u8], comment: &str) -> String {
    minisig(bytes, comment) + &PQ_KEY.sign_under(CONTEXT, bytes, comment)
}

/// The signatures file of a printer list signed at `at`.
pub fn sign_list_at(bytes: &[u8], at: u64) -> String {
    sign_with_comment(bytes, &format!("file:installer/manifest.json signed:{at}"))
}

pub fn sign_list(bytes: &[u8]) -> String {
    sign_list_at(bytes, SIGNED_AT)
}

/// The signatures file of a printer database signed at `at`.
pub fn sign_db_at(bytes: &[u8], at: u64) -> String {
    let comment = format!("file:installer/printer_database.json signed:{at}");
    sign_with_comment(bytes, &comment)
}

pub fn sign_db(bytes: &[u8]) -> String {
    sign_db_at(bytes, SIGNED_AT)
}

/// The signatures file of an app bundle over `comment`.
pub fn sign_app_comment(bytes: &[u8], comment: &str) -> String {
    minisig(bytes, comment) + &PQ_KEY.sign_under(APP_CONTEXT, bytes, comment)
}

/// The signatures file of an app bundle, as the release workflow signs it.
pub fn sign_app(bytes: &[u8], version: &str, target: &str, kind: &str) -> String {
    let what = format!("version:{version} target:{target} kind:{kind}");
    sign_app_comment(
        bytes,
        &format!("file:installer/app {what} signed:{SIGNED_AT}"),
    )
}

/// Writes `bytes` to `path` and `sig` where the app looks for its signatures.
pub fn write_signed(path: &Path, bytes: &[u8], sig: String) {
    std::fs::write(path, bytes).unwrap();
    std::fs::write(signatures_location(&path.to_string_lossy(), bytes), sig).unwrap();
}
