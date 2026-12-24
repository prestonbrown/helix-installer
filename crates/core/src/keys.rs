// SPDX-License-Identifier: GPL-3.0-or-later

//! The public keys signed files are checked against, and where the printer list is published.

use std::borrow::Cow;

/// The keys the printer list, the printer database and the installer's own updates must be signed
/// with, all of them. They sign nothing else, and no HelixScreen release key signs these files.
#[derive(Debug, Clone)]
pub struct ListKeys {
    /// The text of a minisign `.pub` file, or its bare base64 key line.
    pub minisign: Cow<'static, str>,
    /// The text of a post-quantum `.pub` file: one key line per algorithm.
    pub pq: Cow<'static, str>,
}

const PRINTER_LIST_PQ: &str = include_str!("keys/printer-list-pq.pub");

/// The production printer list keys: `keys/printer-list.pub` and `keys/printer-list-pq.pub`, the
/// only place they are set. Changing one means every installed app stops trusting the published
/// list and every update, so they are permanent (`docs/SIGNING.md`). A debug build can be given others in
/// `HELIX_INSTALLER_PUBKEY` and `HELIX_INSTALLER_PQ_PUBKEY`.
pub static PRINTER_LIST_KEYS: ListKeys = ListKeys {
    minisign: Cow::Borrowed(include_str!("keys/printer-list.pub")),
    pq: Cow::Borrowed(PRINTER_LIST_PQ),
};

/// Whether `keys/printer-list-pq.pub` holds keys rather than its placeholder. Without them no
/// published list verifies, so the app refuses to compile in release mode.
pub const PRINTER_LIST_KEYS_SET: bool = crate::pq_sig::has_pq_key_lines(PRINTER_LIST_PQ);

/// Where the signed printer list is fetched from; its signatures are at
/// `manifest_sig::signatures_location`.
pub const DEFAULT_MANIFEST_URL: &str = "https://releases.helixscreen.org/installer/manifest.json";

/// The printer list location to use: `override_` when set and non-empty, else the published one.
pub fn manifest_location(override_: Option<String>) -> String {
    override_
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

/// The public half of the key release builds are signed with for the in-app updater (the text
/// printed by `npx tauri signer generate`). Installed copies accept only updates signed with its
/// private half, besides `PRINTER_LIST_KEYS` (`app_update`), so it is permanent (`docs/SIGNING.md`); blank switches update checks off.
pub const UPDATER_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEQ4QUUzMzg4NkRFMjgyNzgKUldSNGd1SnRpRE91MkkxRkJhbU9yV2xreDFNNVBOcEQ4Wk1qMkhLc1IyOExNOGlHRUlBd2gzNVEK";

/// Where the app looks for a newer release: a Tauri updater manifest.
pub const UPDATE_ENDPOINT: &str = "https://releases.helixscreen.org/installer/app/latest.json";

/// `key` trimmed, or `None` when it is blank, meaning updates are switched off.
pub fn updater_key(key: &str) -> Option<&str> {
    optional_key(key)
}

/// `key` trimmed, or `None` when it is blank.
fn optional_key(key: &str) -> Option<&str> {
    let key = key.trim();
    (!key.is_empty()).then_some(key)
}

/// The keys HelixScreen's release lists must be signed with (`docs/SIGNING.md`). A list is read
/// only when its Ed25519, ML-DSA-87 and SLH-DSA-SHAKE-128f signatures all verify, each by a key
/// its channel trusts: `release` and `release_pq` on every channel, `dev` and `dev_pq` on the
/// dev channel only.
#[derive(Debug, Clone)]
pub struct ReleaseKeys {
    /// The text of a minisign `.pub` file, or its bare base64 key line.
    pub release: Cow<'static, str>,
    pub dev: Cow<'static, str>,
    /// The text of a post-quantum `.pub` file: one key line per algorithm.
    pub release_pq: Cow<'static, str>,
    pub dev_pq: Cow<'static, str>,
}

/// The public keys HelixScreen's release workflow signs with, the same ones HelixScreen's own
/// updater compiles in: `.github/release-minisign.pub` (key id A91F86E5AB692257),
/// `release-minisign-dev.pub`, `release-pq.pub` and `release-pq-dev.pub` in its repository.
pub static RELEASE_KEYS: ReleaseKeys = ReleaseKeys {
    release: Cow::Borrowed("RWRXImmr5YYfqd5aaV48WN+50k5e83NgKuEtxECC6agLUBkXG7t7AH9S"),
    dev: Cow::Borrowed("RWQ5WGSrpMb3A20ZeKsMXemkvV0Cbbhtf2H+IecKhyrn/ln5w3zhM0tv"),
    release_pq: Cow::Borrowed(include_str!("keys/release-pq.pub")),
    dev_pq: Cow::Borrowed(include_str!("keys/release-pq-dev.pub")),
};
