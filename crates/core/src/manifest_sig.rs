// SPDX-License-Identifier: GPL-3.0-or-later

//! Signature checks: the installer's own printer list and database, and HelixScreen's release
//! lists (its own updates are `app_update`'s). Each needs an Ed25519 (minisign), an ML-DSA-87 and an SLH-DSA-SHAKE-128f signature
//! over the same trusted comment, all checked in `verify_all`. Release lists and printer lists
//! have separate keys, post-quantum context strings and trusted comments, so neither can pass
//! as the other.

use crate::cache::sha256_hex;
use crate::keys::{ListKeys, ReleaseKeys};
use crate::pq_sig::{
    pq_keys_disjoint, verify_pq, PqSigError, PRINTER_LIST_CONTEXT, RELEASE_CONTEXT,
};
use minisign_verify::{PublicKey, Signature};

/// `key` is either the text of a minisign `.pub` file or its bare base64 key line.
fn minisign_key(key: &str) -> Option<PublicKey> {
    PublicKey::decode(key)
        .or_else(|_| PublicKey::from_base64(key.trim()))
        .ok()
}

/// The two signature files published beside a release list, as fetched.
#[derive(Debug, Clone, Copy)]
pub struct ListSignatures<'a> {
    /// The text of `<list>.minisig`: Ed25519.
    pub minisig: &'a str,
    /// The text of `<list>.pqsig`: ML-DSA-87 and SLH-DSA-SHAKE-128f.
    pub pqsig: &'a str,
}

/// Why a channel's release list was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSigError {
    /// The Ed25519 signature does not verify over the bytes by a key the channel trusts, or is
    /// malformed.
    BadSignature,
    /// The Ed25519 signature verifies, but the post-quantum ones do not.
    PostQuantum(PqSigError),
    /// Every signature verifies, but their trusted comment is not the one `channel`'s list is
    /// signed with.
    WrongChannel { expected: String, found: String },
}

/// Why the three signatures of a list were refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    /// It does not verify over the bytes by a trusted key, or is malformed.
    #[error("the Ed25519 signature does not verify")]
    Ed25519,
    /// The Ed25519 signature verifies, but the post-quantum ones do not.
    #[error("the post-quantum signature check failed: {0}")]
    PostQuantum(#[from] PqSigError),
}

impl From<SignatureError> for ChannelSigError {
    fn from(e: SignatureError) -> Self {
        match e {
            SignatureError::Ed25519 => ChannelSigError::BadSignature,
            SignatureError::PostQuantum(e) => ChannelSigError::PostQuantum(e),
        }
    }
}

/// The trusted comment of `sigs` once all three signatures cover it and `bytes`, each by a key
/// among those given. The comment is read only after the minisign signature verified: its global
/// signature covers the comment, so it cannot have been edited since signing.
fn verify_all(
    bytes: &[u8],
    sigs: ListSignatures,
    context: &[u8],
    minisign_keys: &[&str],
    pq_keys: &[&str],
) -> Result<String, SignatureError> {
    // minisign-verify ignores anything after the fourth line; the updater refuses it.
    if sigs.minisig.trim().lines().count() != 4 {
        return Err(SignatureError::Ed25519);
    }
    let sig = Signature::decode(sigs.minisig).map_err(|_| SignatureError::Ed25519)?;
    if !minisign_keys
        .iter()
        .filter_map(|key| minisign_key(key))
        .any(|key| key.verify(bytes, &sig, false).is_ok())
    {
        return Err(SignatureError::Ed25519);
    }
    let comment = sig.trusted_comment();
    verify_pq(bytes, sigs.pqsig, comment, context, pq_keys)?;
    Ok(comment.to_string())
}

/// The channel whose list the dev keys may sign as well as the release keys.
const DEV_CHANNEL: &str = "dev";

/// The trusted comment the release workflow signs `channel`'s list with.
pub fn channel_trusted_comment(channel: &str) -> String {
    format!("file:manifest.json channel:{channel}")
}

/// Accepts `bytes` as `channel`'s release list only when all three of its signatures verify,
/// each by a key in `keys` that the channel trusts, and their trusted comment is exactly
/// `file:manifest.json channel:<channel>`. HelixScreen's own updater applies the same rule
/// (`release_signature::verify_channel_manifest`).
pub fn verify_channel_signatures(
    bytes: &[u8],
    sigs: ListSignatures,
    channel: &str,
    keys: &ReleaseKeys,
) -> Result<(), ChannelSigError> {
    let (minisign_keys, pq_keys) = if channel == DEV_CHANNEL {
        (
            vec![&keys.release, &keys.dev],
            vec![&keys.release_pq, &keys.dev_pq],
        )
    } else {
        (vec![&keys.release], vec![&keys.release_pq])
    };
    let pq_keys: Vec<&str> = pq_keys.into_iter().map(|k| k.as_ref()).collect();
    let minisign_keys: Vec<&str> = minisign_keys.into_iter().map(|k| k.as_ref()).collect();
    let found = verify_all(bytes, sigs, RELEASE_CONTEXT, &minisign_keys, &pq_keys)?;
    let expected = channel_trusted_comment(channel);
    if found == expected {
        Ok(())
    } else {
        Err(ChannelSigError::WrongChannel { expected, found })
    }
}

/// The largest printer list or printer database read: each is well under 1 MiB.
pub const MAX_LIST_BYTES: usize = 4 << 20;
/// The largest signatures file read, a list's or an app bundle's: it is about 30 KB.
pub const MAX_LIST_SIG_BYTES: usize = 64 * 1024;

/// A file the installer's printer list keys sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedList {
    Printers,
    Database,
}

impl SignedList {
    pub const ALL: [SignedList; 2] = [SignedList::Printers, SignedList::Database];

    /// The name it is published under, in `installer/`.
    pub fn file_name(self) -> &'static str {
        match self {
            SignedList::Printers => "manifest.json",
            SignedList::Database => crate::printer_db::FILE_NAME,
        }
    }

    /// The trusted comment it is signed with at `signed_at` (Unix seconds).
    fn trusted_comment(self, signed_at: u64) -> String {
        format!("file:installer/{} signed:{signed_at}", self.file_name())
    }

    /// When it was signed, from a trusted comment that is exactly this file's.
    fn signed_at(self, comment: &str) -> Option<u64> {
        let at = comment.rsplit_once(':')?.1.parse().ok()?;
        (comment == self.trusted_comment(at)).then_some(at)
    }
}

/// Where the signatures of the list or app bundle `bytes`, itself at `location` (a URL or a
/// path), are: a file named by its own hash. Publishing the signatures first means whoever reads
/// a file, old or new, finds the signatures that belong to it.
pub fn signatures_location(location: &str, bytes: &[u8]) -> String {
    format!("{location}.{}.sig", sha256_hex(bytes))
}

/// Why a printer list or printer database was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ListSigError {
    #[error(transparent)]
    Signature(#[from] SignatureError),
    #[error("it was signed as {found:?}, not as {expected}")]
    WrongFile {
        expected: &'static str,
        found: String,
    },
    #[error("it was signed before the copy this installer already has")]
    Older,
}

/// The trusted comment of `sig` once all three signatures in it verify over `bytes` under
/// `context` by `keys`. `sig` is a `.minisig` file's four lines followed by a `.pqsig` file's.
pub(crate) fn verify_joined(
    bytes: &[u8],
    sig: &str,
    context: &[u8],
    keys: &ListKeys,
) -> Result<String, SignatureError> {
    let minisig_end = sig
        .match_indices('\n')
        .nth(3)
        .map_or(sig.len(), |(i, _)| i + 1);
    let (minisig, pqsig) = sig.split_at(minisig_end);
    let sigs = ListSignatures { minisig, pqsig };
    verify_all(bytes, sigs, context, &[&keys.minisign], &[&keys.pq])
}

/// Accepts `bytes` as `list` only when all three signatures in `sig` (as `verify_joined` reads
/// it) verify by `keys` and their trusted comment names `list`; returns when it was signed (Unix
/// seconds).
pub fn verify_list_signatures(
    bytes: &[u8],
    sig: &str,
    list: SignedList,
    keys: &ListKeys,
) -> Result<u64, ListSigError> {
    let found = verify_joined(bytes, sig, PRINTER_LIST_CONTEXT, keys)?;
    list.signed_at(&found).ok_or(ListSigError::WrongFile {
        expected: list.file_name(),
        found,
    })
}

/// Why `keys` cannot be the printer list's keys beside `release`, if they cannot.
pub fn list_keys_problem(keys: &ListKeys, release: &ReleaseKeys) -> Option<&'static str> {
    fn key_line(key: &str) -> Option<&str> {
        key.trim().lines().last()
    }
    if minisign_key(&keys.minisign).is_none() {
        return Some("the minisign key is missing or unusable");
    }
    if [&release.release, &release.dev]
        .iter()
        .any(|k| key_line(k) == key_line(&keys.minisign))
    {
        return Some("the minisign key is also a release key");
    }
    for set in [&release.release_pq, &release.dev_pq] {
        match pq_keys_disjoint(&keys.pq, set) {
            None => return Some("the post-quantum keys are missing or unusable"),
            Some(false) => return Some("a post-quantum key is also a release key"),
            Some(true) => {}
        }
    }
    None
}
