// SPDX-License-Identifier: GPL-3.0-or-later

//! Signature checks: minisign for the printer list and database, and all three signatures of a
//! HelixScreen release list.

use crate::keys::ReleaseKeys;
use crate::manifest::ManifestError;
use crate::pq_sig::{verify_pq, PqSigError};
use minisign_verify::{PublicKey, Signature};

/// Checks `sig` (the text of a `.minisig` file) over `bytes` against `pubkey`, which is either
/// the text of a minisign `.pub` file or its bare base64 key line.
pub fn verify_signature(bytes: &[u8], sig: &str, pubkey: &str) -> Result<(), ManifestError> {
    let key = PublicKey::decode(pubkey)
        .or_else(|_| PublicKey::from_base64(pubkey.trim()))
        .map_err(|_| ManifestError::BadSignature)?;
    let sig = Signature::decode(sig).map_err(|_| ManifestError::BadSignature)?;
    key.verify(bytes, &sig, false)
        .map_err(|_| ManifestError::BadSignature)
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

/// The channel whose list the dev keys may sign as well as the release keys.
const DEV_CHANNEL: &str = "dev";

/// The trusted comment the release workflow signs `channel`'s list with.
pub fn channel_trusted_comment(channel: &str) -> String {
    format!("file:manifest.json channel:{channel}")
}

/// Accepts `bytes` as `channel`'s release list only when all three of its signatures verify,
/// each by a key in `keys` that the channel trusts, and their trusted comment is exactly
/// `file:manifest.json channel:<channel>`. HelixScreen's own updater applies the same rule
/// (`release_signature::verify_channel_manifest`). The comment is read only after the minisign
/// signature verified: its global signature covers the comment, so it cannot have been edited
/// since signing.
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
    // minisign-verify ignores anything after the fourth line; the updater refuses it.
    if sigs.minisig.trim().lines().count() != 4
        || !minisign_keys
            .iter()
            .any(|key| verify_signature(bytes, sigs.minisig, key).is_ok())
    {
        return Err(ChannelSigError::BadSignature);
    }
    let sig = Signature::decode(sigs.minisig).map_err(|_| ChannelSigError::BadSignature)?;
    let found = sig.trusted_comment();
    let pq_keys: Vec<&str> = pq_keys.into_iter().map(|k| k.as_ref()).collect();
    verify_pq(bytes, sigs.pqsig, found, &pq_keys).map_err(ChannelSigError::PostQuantum)?;
    let expected = channel_trusted_comment(channel);
    if found == expected {
        Ok(())
    } else {
        Err(ChannelSigError::WrongChannel {
            expected,
            found: found.to_string(),
        })
    }
}
