// SPDX-License-Identifier: GPL-3.0-or-later

//! HelixScreen release lists published the way the release workflow publishes them: each
//! channel's `manifest.json` with its `.minisig` and `.pqsig` beside it, made with test release
//! keys (`fixtures/release_test_key.*` and a seeded post-quantum pair, never the real ones).

#![allow(dead_code)]

use helix_installer_core::keys::ReleaseKeys;
use helix_installer_core::manifest::Channel;
use helix_installer_core::steps::helix_install::releases_manifest_url;
use helix_installer_core::transport::fake::FakeFetch;
use pq_test_key::PqTestKey;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::LazyLock;

/// The post-quantum half of the test release key.
static PQ_KEY: LazyLock<PqTestKey> = LazyLock::new(|| PqTestKey::new(1));

/// A file in this crate's `tests/fixtures`; the app's tests include this module too.
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures")
        .join(name)
}

/// The public halves of the test release keys, as a runner is given them. No dev key.
pub fn release_keys() -> ReleaseKeys {
    let release = std::fs::read_to_string(fixture("release_test_key.pub")).unwrap();
    ReleaseKeys {
        release: release.into(),
        release_pq: PQ_KEY.public_text().into(),
        dev: "".into(),
        dev_pq: "".into(),
    }
}

/// A prehashed minisign signature over `bytes` with the secret key in `fixtures/<key_file>`.
pub fn sign_with(key_file: &str, bytes: &[u8]) -> String {
    sign_with_comment(key_file, bytes, None)
}

/// The trusted comment the release workflow signs `channel`'s list with.
pub fn channel_comment(channel: Channel) -> String {
    format!("file:manifest.json channel:{}", channel.as_str())
}

/// Like `sign_with`, with the signature's trusted comment set to `comment` (minisign's default
/// when `None`).
pub fn sign_with_comment(key_file: &str, bytes: &[u8], comment: Option<&str>) -> String {
    let text = std::fs::read_to_string(fixture(key_file)).unwrap();
    let sk = minisign::SecretKeyBox::from_string(&text)
        .unwrap()
        .into_unencrypted_secret_key()
        .unwrap();
    minisign::sign(None, &sk, Cursor::new(bytes), comment, None)
        .unwrap()
        .into_string()
}

/// The URL a release list's post-quantum signatures are published at.
pub fn pq_signature_url(channel: Channel) -> String {
    format!("{}.pqsig", releases_manifest_url(channel))
}

/// The URL a release list's minisign signature is published at.
pub fn signature_url(channel: Channel) -> String {
    format!("{}.minisig", releases_manifest_url(channel))
}

/// Serves `bytes` as `channel`'s release list, signed with the test release keys.
pub fn publish_release_list(fetch: &FakeFetch, channel: Channel, bytes: Vec<u8>) {
    publish_with_comment(fetch, channel, bytes, &channel_comment(channel));
}

/// Serves `channel`'s list at its URL, signed with the test release keys under `comment`.
pub fn publish_with_comment(fetch: &FakeFetch, channel: Channel, bytes: Vec<u8>, comment: &str) {
    fetch.add(
        &signature_url(channel),
        sign_with_comment("release_test_key.sec", &bytes, Some(comment)).into_bytes(),
    );
    fetch.add(
        &pq_signature_url(channel),
        PQ_KEY.sign(&bytes, comment).into_bytes(),
    );
    fetch.add(&releases_manifest_url(channel), bytes);
}

/// Writes a new test release key pair to `fixtures/release_test_key.*`; run through the ignored
/// `regenerate_release_test_keypair` test.
pub fn regenerate_release_test_keypair() {
    let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    std::fs::write(
        fixture("release_test_key.pub"),
        kp.pk.to_box().unwrap().into_string(),
    )
    .unwrap();
    std::fs::write(
        fixture("release_test_key.sec"),
        kp.sk.to_box(None).unwrap().into_string(),
    )
    .unwrap();
}
