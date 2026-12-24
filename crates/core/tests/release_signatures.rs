// SPDX-License-Identifier: GPL-3.0-or-later

//! The three signatures of a HelixScreen release list, over files HelixScreen's own release
//! tooling signed (`fixtures/release_signing/README.md`), so both sides are held to one format.

use base64::prelude::{Engine, BASE64_STANDARD};
use helix_installer_core::keys::{ReleaseKeys, RELEASE_KEYS};
use helix_installer_core::manifest_sig::{
    verify_channel_signatures, ChannelSigError, ListSignatures,
};
use helix_installer_core::pq_sig::{PqAlg, PqSigError};

fn text(name: &str) -> String {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/release_signing/"
    );
    std::fs::read_to_string(format!("{dir}{name}")).unwrap()
}

/// A release list with its two signature files.
#[derive(Clone)]
struct Signed {
    list: String,
    minisig: String,
    pqsig: String,
}

impl Signed {
    fn read(list: &str, sig: &str) -> Signed {
        Signed {
            list: text(list),
            minisig: text(&format!("{sig}.minisig")),
            pqsig: text(&format!("{sig}.pqsig")),
        }
    }

    fn verify(&self, channel: &str, keys: &ReleaseKeys) -> Result<(), ChannelSigError> {
        let sigs = ListSignatures {
            minisig: &self.minisig,
            pqsig: &self.pqsig,
        };
        verify_channel_signatures(self.list.as_bytes(), sigs, channel, keys)
    }
}

fn beta() -> Signed {
    Signed::read("beta_manifest.json", "beta_manifest")
}

/// `<release>.pub` and its post-quantum half trusted on every channel, `<dev>`'s on dev.
fn keys(release: &str, dev: &str) -> ReleaseKeys {
    let pub_of = |name: &str| text(&format!("{name}.pub")).into();
    ReleaseKeys {
        release: pub_of(release),
        release_pq: pub_of(&format!("{release}.pq")),
        dev: pub_of(dev),
        dev_pq: pub_of(&format!("{dev}.pq")),
    }
}

/// `file` with one bit of the last byte line `n` decodes to flipped.
fn flip_in_line(file: &str, n: usize) -> String {
    let mut lines: Vec<String> = file.lines().map(str::to_string).collect();
    let mut bytes = BASE64_STANDARD.decode(&lines[n]).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    lines[n] = BASE64_STANDARD.encode(bytes);
    lines.join("\n") + "\n"
}

/// `file` with line `n` replaced by `with`, or removed.
fn with_line(file: &str, n: usize, with: Option<&str>) -> String {
    let mut lines: Vec<&str> = file.lines().collect();
    match with {
        Some(l) => lines[n] = l,
        None => {
            lines.remove(n);
        }
    }
    lines.join("\n") + "\n"
}

fn pq(e: PqSigError) -> Result<(), ChannelSigError> {
    Err(ChannelSigError::PostQuantum(e))
}

const ML: PqAlg = PqAlg::MlDsa87;
const SLH: PqAlg = PqAlg::SlhDsaShake128f;

#[test]
fn a_list_with_all_three_signatures_is_accepted() {
    let k = keys("channels", "other");
    assert_eq!(beta().verify("beta", &k), Ok(()));
    let stable = Signed::read("stable_manifest.json", "stable_manifest");
    assert_eq!(stable.verify("stable", &k), Ok(()));
}

#[test]
fn a_published_list_verifies_by_the_built_in_keys() {
    let s = Signed::read("published_stable.json", "published_stable.json");
    assert_eq!(s.verify("stable", &RELEASE_KEYS), Ok(()));
    // The dev keys sign no list published today; a set that did not parse would refuse this one
    // with `BadKeys`.
    assert!(matches!(
        s.verify("dev", &RELEASE_KEYS),
        Err(ChannelSigError::WrongChannel { .. })
    ));
}

#[test]
fn breaking_any_one_signature_refuses_the_list() {
    let k = keys("channels", "other");
    let good = beta();
    let mut s = good.clone();
    s.minisig = flip_in_line(&good.minisig, 1);
    assert_eq!(s.verify("beta", &k), Err(ChannelSigError::BadSignature));
    for (line, alg) in [(2, ML), (3, SLH)] {
        let mut s = good.clone();
        s.pqsig = flip_in_line(&good.pqsig, line);
        assert_eq!(s.verify("beta", &k), pq(PqSigError::BadSignature(alg)));
        s.pqsig = with_line(&good.pqsig, line, None);
        assert_eq!(s.verify("beta", &k), pq(PqSigError::Missing(alg)));
    }
}

#[test]
fn a_damaged_pqsig_is_refused() {
    let k = keys("channels", "other");
    let good = beta();
    let ml_line = good.pqsig.lines().nth(2).unwrap();
    for bad in [
        String::new(),
        "<html>not found</html>".to_string(),
        good.pqsig[..good.pqsig.len() / 2].to_string(),
        with_line(&good.pqsig, 1, None),
        with_line(&good.pqsig, 2, Some("")),
        with_line(&good.pqsig, 3, Some(ml_line)),
    ] {
        let s = Signed {
            pqsig: bad,
            ..good.clone()
        };
        assert_eq!(
            s.verify("beta", &k),
            pq(PqSigError::Malformed),
            "{:.80}",
            s.pqsig
        );
    }
    // A signature of an algorithm added later is ignored.
    let later = BASE64_STANDARD.encode(b"X9 a signature this version cannot check");
    let s = Signed {
        pqsig: format!("{}{later}\n", good.pqsig),
        ..good
    };
    assert_eq!(s.verify("beta", &k), Ok(()));
}

#[test]
fn a_pqsig_by_another_key_or_for_another_list_is_refused() {
    // The channel trusts the minisign key of this list but another post-quantum pair.
    let mut k = keys("channels", "other");
    k.release_pq = keys("other", "other").release_pq;
    assert_eq!(beta().verify("beta", &k), pq(PqSigError::WrongKey(ML)));

    let k = keys("channels", "other");
    let mut s = beta();
    s.pqsig = Signed::read("stable_manifest.json", "stable_manifest").pqsig;
    assert_eq!(s.verify("beta", &k), pq(PqSigError::CommentMismatch));
}

#[test]
fn a_list_signed_for_another_channel_is_refused() {
    let refused = beta().verify("stable", &keys("channels", "other"));
    let Err(ChannelSigError::WrongChannel { expected, found }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(expected, "file:manifest.json channel:stable");
    assert_eq!(found, "file:manifest.json channel:beta");
}

#[test]
fn the_dev_keys_sign_only_the_dev_list() {
    let dev = Signed::read("manifest.json", "good");
    assert_eq!(dev.verify("dev", &keys("test", "other")), Ok(()));
    let k = keys("other", "test");
    assert_eq!(dev.verify("dev", &k), Ok(()));
    assert_eq!(dev.verify("beta", &k), Err(ChannelSigError::BadSignature));
    // On another channel the dev post-quantum pair is not trusted beside the release minisign key.
    let mut k = keys("channels", "channels");
    k.release_pq = keys("other", "other").release_pq;
    assert_eq!(beta().verify("beta", &k), pq(PqSigError::WrongKey(ML)));
}

#[test]
fn a_legacy_or_padded_minisig_is_refused() {
    let k = keys("test", "other");
    let legacy = Signed::read("manifest.json", "legacy");
    assert_eq!(legacy.verify("dev", &k), Err(ChannelSigError::BadSignature));
    let mut padded = Signed::read("manifest.json", "good");
    padded.minisig += "extra line\n";
    assert_eq!(padded.verify("dev", &k), Err(ChannelSigError::BadSignature));
}

#[test]
fn unusable_built_in_keys_accept_nothing() {
    let good = keys("channels", "other");
    let set = good.release_pq.to_string();
    for bad in [
        String::new(),
        with_line(&set, 1, None),
        with_line(&set, 2, None),
        flip_in_line(&set, 2),
    ] {
        let k = ReleaseKeys {
            release_pq: bad.into(),
            ..good.clone()
        };
        assert_eq!(beta().verify("beta", &k), pq(PqSigError::BadKeys));
    }
    let k = ReleaseKeys {
        release: "".into(),
        ..good
    };
    assert_eq!(
        beta().verify("beta", &k),
        Err(ChannelSigError::BadSignature)
    );
}
