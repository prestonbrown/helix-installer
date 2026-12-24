// SPDX-License-Identifier: GPL-3.0-or-later

//! The post-quantum half of a HelixScreen release list's signatures: its `.pqsig` file.
//!
//! ```text
//! untrusted comment: <anything>
//! trusted comment: <exactly the .minisig's trusted comment>
//! <base64: "M8" | key id (8) | ML-DSA-87 signature (4627)>
//! <base64: "S1" | key id (8) | SLH-DSA-SHAKE-128f signature (17088)>
//! ```
//!
//! Both signatures cover the SHA-512 of the list followed by the trusted comment, under the
//! FIPS 204/205 context string `helixscreen-release-v1`. A key line is laid out the same way with
//! the public key in place of the signature, and its key id is the first 8 bytes of the key's
//! SHA-512. The format is HelixScreen's (`docs/devel/RELEASE_SIGNING.md` in its repository).

use base64::prelude::{Engine, BASE64_STANDARD};
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa87};
use sha2::{Digest, Sha512};
use slh_dsa::Shake128f;

const CONTEXT: &[u8] = b"helixscreen-release-v1";
const TAG_LEN: usize = 2;
const KEY_ID_LEN: usize = 8;
const HEADER_LEN: usize = TAG_LEN + KEY_ID_LEN;
const UNTRUSTED_PREFIX: &str = "untrusted comment: ";
const TRUSTED_PREFIX: &str = "trusted comment: ";

/// The algorithms a release list must be signed with, besides Ed25519.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PqAlg {
    MlDsa87,
    SlhDsaShake128f,
}

impl PqAlg {
    const ALL: [PqAlg; 2] = [PqAlg::MlDsa87, PqAlg::SlhDsaShake128f];

    fn tag(self) -> &'static [u8; TAG_LEN] {
        match self {
            PqAlg::MlDsa87 => b"M8",
            PqAlg::SlhDsaShake128f => b"S1",
        }
    }

    fn key_len(self) -> usize {
        match self {
            PqAlg::MlDsa87 => 2592,
            PqAlg::SlhDsaShake128f => 32,
        }
    }

    fn sig_len(self) -> usize {
        match self {
            PqAlg::MlDsa87 => 4627,
            PqAlg::SlhDsaShake128f => 17088,
        }
    }

    /// The algorithm of a decoded key or signature line; `None` for a tag this build does not
    /// know.
    fn of(line: &[u8]) -> Option<PqAlg> {
        Self::ALL.into_iter().find(|a| line.starts_with(a.tag()))
    }

    /// Whether `sig` is a signature of `msg` by `key` under `CONTEXT`. A key or signature that
    /// does not decode verifies nothing.
    fn verifies(self, key: &[u8], msg: &[u8], sig: &[u8]) -> bool {
        match self {
            PqAlg::MlDsa87 => {
                let Ok(key) = EncodedVerifyingKey::<MlDsa87>::try_from(key) else {
                    return false;
                };
                EncodedSignature::<MlDsa87>::try_from(sig)
                    .ok()
                    .and_then(|sig| ml_dsa::Signature::<MlDsa87>::decode(&sig))
                    .is_some_and(|sig| {
                        ml_dsa::VerifyingKey::<MlDsa87>::decode(&key)
                            .verify_with_context(msg, CONTEXT, &sig)
                    })
            }
            PqAlg::SlhDsaShake128f => {
                let (Ok(key), Ok(sig)) = (
                    slh_dsa::VerifyingKey::<Shake128f>::try_from(key),
                    slh_dsa::Signature::<Shake128f>::try_from(sig),
                ) else {
                    return false;
                };
                key.try_verify_with_context(msg, CONTEXT, &sig).is_ok()
            }
        }
    }
}

impl std::fmt::Display for PqAlg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PqAlg::MlDsa87 => "ML-DSA-87",
            PqAlg::SlhDsaShake128f => "SLH-DSA-SHAKE-128f",
        })
    }
}

/// Why a `.pqsig` was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PqSigError {
    /// A trusted key set is not key lines, or lacks an algorithm.
    #[error("this build's post-quantum release keys are unusable")]
    BadKeys,
    #[error("it has no {0} signature")]
    Missing(PqAlg),
    /// Not the `.pqsig` layout, bad base64, a wrong length or a repeated line.
    #[error("it is damaged or incomplete")]
    Malformed,
    #[error("it was made for a different list than the .minisig")]
    CommentMismatch,
    #[error("its {0} signature is by a key this channel does not trust")]
    WrongKey(PqAlg),
    #[error("its {0} signature does not match the list")]
    BadSignature(PqAlg),
}

/// A decoded key or signature line of a known algorithm.
struct Line {
    alg: PqAlg,
    bytes: Vec<u8>,
}

impl Line {
    fn key_id(&self) -> &[u8] {
        &self.bytes[TAG_LEN..HEADER_LEN]
    }

    /// The key or signature after the tag and key id.
    fn body(&self) -> &[u8] {
        &self.bytes[HEADER_LEN..]
    }
}

/// The bytes of one base64 line; `None` for a blank line or one that is not strict base64.
fn decode_line(line: &str) -> Option<Vec<u8>> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    BASE64_STANDARD.decode(line).ok()
}

/// The keys of one post-quantum `.pub` text; `None` when a line is not a sound key line or an
/// algorithm has no key.
fn parse_keys(text: &str) -> Option<Vec<Line>> {
    let mut keys = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(UNTRUSTED_PREFIX) {
            continue;
        }
        let bytes = decode_line(line)?;
        let alg = PqAlg::of(&bytes)?;
        if bytes.len() != HEADER_LEN + alg.key_len() {
            return None;
        }
        let key = Line { alg, bytes };
        if !Sha512::digest(key.body()).starts_with(key.key_id()) {
            return None;
        }
        keys.push(key);
    }
    PqAlg::ALL
        .iter()
        .all(|alg| keys.iter().any(|k| k.alg == *alg))
        .then_some(keys)
}

/// Accepts `pqsig` (the text of a `.pqsig` file) only when it carries `trusted_comment` and
/// both an ML-DSA-87 and an SLH-DSA-SHAKE-128f signature over `bytes` and that comment, each by a
/// key in one of `key_sets` (texts of post-quantum `.pub` files). A line with an unknown tag is
/// left for a later version to check, so an algorithm can be added without breaking this one.
pub fn verify_pq(
    bytes: &[u8],
    pqsig: &str,
    trusted_comment: &str,
    key_sets: &[&str],
) -> Result<(), PqSigError> {
    let mut trusted = Vec::new();
    for set in key_sets {
        trusted.extend(parse_keys(set).ok_or(PqSigError::BadKeys)?);
    }

    let mut lines = pqsig.trim().lines();
    if !lines
        .next()
        .is_some_and(|l| l.starts_with(UNTRUSTED_PREFIX))
    {
        return Err(PqSigError::Malformed);
    }
    let comment = lines
        .next()
        .and_then(|l| l.strip_prefix(TRUSTED_PREFIX))
        .ok_or(PqSigError::Malformed)?;
    if comment != trusted_comment {
        return Err(PqSigError::CommentMismatch);
    }
    let mut sigs: Vec<Line> = Vec::new();
    for line in lines {
        let bytes = decode_line(line).ok_or(PqSigError::Malformed)?;
        let Some(alg) = PqAlg::of(&bytes) else {
            continue;
        };
        if bytes.len() != HEADER_LEN + alg.sig_len() || sigs.iter().any(|s| s.alg == alg) {
            return Err(PqSigError::Malformed);
        }
        sigs.push(Line { alg, bytes });
    }

    let mut msg = Sha512::digest(bytes).to_vec();
    msg.extend_from_slice(trusted_comment.as_bytes());
    for alg in PqAlg::ALL {
        let sig = sigs
            .iter()
            .find(|s| s.alg == alg)
            .ok_or(PqSigError::Missing(alg))?;
        let key = trusted
            .iter()
            .find(|k| k.alg == alg && k.key_id() == sig.key_id())
            .ok_or(PqSigError::WrongKey(alg))?;
        if !alg.verifies(key.body(), &msg, sig.body()) {
            return Err(PqSigError::BadSignature(alg));
        }
    }
    Ok(())
}
