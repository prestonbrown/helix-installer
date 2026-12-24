// SPDX-License-Identifier: GPL-3.0-or-later

//! Throwaway post-quantum keys for tests, signing `.pqsig` files the way HelixScreen's release
//! workflow and the installer's printer list workflow do. A crate of its own so nothing that signs is in the app, and so the
//! workspace can optimize it in test builds, where one unoptimized SLH-DSA signature takes
//! seconds. It spells out the file format itself rather than sharing the verifier's constants.

use base64::prelude::{Engine, BASE64_STANDARD};
use ml_dsa::signature::Keypair;
use ml_dsa::MlDsa87;
use sha2::{Digest, Sha512};
use slh_dsa::Shake128f;

const RELEASE_CONTEXT: &[u8] = b"helixscreen-release-v1";

/// An ML-DSA-87 and an SLH-DSA-SHAKE-128f key.
pub struct PqTestKey {
    ml: ml_dsa::SigningKey<MlDsa87>,
    slh: slh_dsa::SigningKey<Shake128f>,
}

/// One base64 line: tag, the key id of `key`, then `body`.
fn line(tag: &[u8; 2], key: &[u8], body: &[u8]) -> String {
    let id = &Sha512::digest(key)[..8];
    BASE64_STANDARD.encode([tag.as_slice(), id, body].concat())
}

impl PqTestKey {
    /// The key pair made from `seed`; the same seed always gives the same pair.
    pub fn new(seed: u8) -> PqTestKey {
        let part = [seed; 16];
        PqTestKey {
            ml: ml_dsa::SigningKey::from_seed(&[seed; 32].into()),
            slh: slh_dsa::SigningKey::slh_keygen_internal(&part, &part, &part),
        }
    }

    fn public(&self) -> (Vec<u8>, Vec<u8>) {
        (
            self.ml.verifying_key().encode().to_vec(),
            self.slh.verifying_key().to_vec(),
        )
    }

    /// The text of the post-quantum `.pub` file.
    pub fn public_text(&self) -> String {
        let (ml, slh) = self.public();
        format!(
            "untrusted comment: test post-quantum public keys\n{}\n{}\n",
            line(b"M8", &ml, &ml),
            line(b"S1", &slh, &slh)
        )
    }

    /// The text of a release list's `.pqsig` file over `bytes` and `trusted_comment`.
    pub fn sign(&self, bytes: &[u8], trusted_comment: &str) -> String {
        self.sign_under(RELEASE_CONTEXT, bytes, trusted_comment)
    }

    /// As `sign`, under another FIPS 204/205 context string.
    pub fn sign_under(&self, context: &[u8], bytes: &[u8], trusted_comment: &str) -> String {
        let mut msg = Sha512::digest(bytes).to_vec();
        msg.extend_from_slice(trusted_comment.as_bytes());
        let ml = self
            .ml
            .expanded_key()
            .sign_deterministic(&msg, context)
            .expect("the context string is short");
        let slh = self
            .slh
            .try_sign_with_context(&msg, context, None)
            .expect("the context string is short");
        let (ml_key, slh_key) = self.public();
        format!(
            "untrusted comment: test post-quantum signatures\n\
             trusted comment: {trusted_comment}\n{}\n{}\n",
            line(b"M8", &ml_key, &ml.encode()),
            line(b"S1", &slh_key, &slh.to_vec())
        )
    }
}
