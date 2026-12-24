// SPDX-License-Identifier: GPL-3.0-or-later

//! The three signatures of a HelixScreen release list, over files HelixScreen's own release
//! tooling signed (`fixtures/release_signing/README.md`), so both sides are held to one format;
//! and those of the installer's own printer list, database and updates.

use base64::prelude::{Engine, BASE64_STANDARD};
use helix_installer_core::app_update::{verify_app_update, AppBundle, AppSigError};
use helix_installer_core::keys::{
    ListKeys, ReleaseKeys, PRINTER_LIST_KEYS, PRINTER_LIST_KEYS_SET, RELEASE_KEYS,
};
use helix_installer_core::manifest::Channel;
use helix_installer_core::manifest_sig::{
    channel_trusted_comment, list_keys_problem, verify_channel_signatures, verify_list_signatures,
    ChannelSigError, ListSigError, ListSignatures, SignatureError, SignedList,
};
use helix_installer_core::pq_sig::{PqAlg, PqSigError};
use helix_installer_core::steps::release::channel_releases;
use helix_installer_core::transport::fake::{
    FakeClock, FakeDrives, FakeFetch, FakeMoonraker, FakeNet, FakeSerial, FakeSsh,
};
use helix_installer_core::transport::Env;
use std::sync::Arc;

#[path = "support/printer_list.rs"]
mod printer_list;
#[path = "support/release_list.rs"]
mod release_list;
use printer_list::{
    list_keys, minisig, sign_app, sign_app_comment, sign_db, sign_list, sign_with_comment, PQ_KEY,
    SIGNED_AT,
};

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

/// Whether `channel_releases` reads the beta list served by `fetch`.
async fn beta_list_read(fetch: FakeFetch) -> bool {
    let env = Env {
        moonraker: Arc::new(FakeMoonraker::new()),
        ssh: Arc::new(FakeSsh::new()),
        drives: Arc::new(FakeDrives::new()),
        fetch: Arc::new(fetch),
        clock: Arc::new(FakeClock::new()),
        net: Arc::new(FakeNet::new()),
        serial: Arc::new(FakeSerial::new()),
    };
    let read = channel_releases(&env, &release_list::release_keys(), &[Channel::Beta]).await;
    !read.is_empty()
}

#[tokio::test]
async fn a_release_list_or_minisig_over_its_size_limit_is_refused() {
    let list = br#"{"version": "1.2.0", "tag": "v1.2.0", "assets": {}}"#.to_vec();
    for (size, read) in [(4 << 20, true), ((4 << 20) + 1, false)] {
        let mut list = list.clone();
        list.resize(size, b' ');
        let fetch = FakeFetch::new();
        release_list::publish_release_list(&fetch, Channel::Beta, list);
        assert_eq!(beta_list_read(fetch).await, read, "{size}-byte list");
    }
    // The untrusted comment is not signed, so padding it leaves a sound signature.
    let sig = release_list::sign_with_comment(
        "release_test_key.sec",
        &list,
        Some(&release_list::channel_comment(Channel::Beta)),
    );
    for (size, read) in [(1024, true), (1025, false)] {
        let pad = "x".repeat(size - sig.len());
        let sig = sig.replacen(
            "untrusted comment: ",
            &format!("untrusted comment: {pad}"),
            1,
        );
        assert_eq!(sig.len(), size);
        let fetch = FakeFetch::new();
        release_list::publish_release_list(&fetch, Channel::Beta, list.clone());
        fetch.add(
            &release_list::signature_url(Channel::Beta),
            sig.into_bytes(),
        );
        assert_eq!(beta_list_read(fetch).await, read, "{size}-byte .minisig");
    }
}

#[test]
fn the_built_in_dev_key_is_helixscreens() {
    let published = text("release-minisign-dev.pub");
    assert_eq!(published.lines().nth(1), Some(&*RELEASE_KEYS.dev));
}

const PRINTERS: SignedList = SignedList::Printers;
const DATABASE: SignedList = SignedList::Database;

fn check(sig: &str, list: SignedList, keys: &ListKeys) -> Result<u64, ListSigError> {
    verify_list_signatures(LIST, sig, list, keys)
}

const LIST: &[u8] = b"{}";

fn refused(e: PqSigError) -> Result<u64, ListSigError> {
    Err(SignatureError::PostQuantum(e).into())
}

#[test]
fn a_printer_list_needs_all_three_signatures() {
    let k = list_keys();
    let good = sign_list(LIST);
    assert_eq!(check(&good, PRINTERS, &k), Ok(SIGNED_AT));
    let no_ed25519 = Err(SignatureError::Ed25519.into());
    // Lines 1 and 3 hold Ed25519 signatures, 6 ML-DSA's and 7 SLH-DSA's.
    for line in [1, 3] {
        let sig = flip_in_line(&good, line);
        assert_eq!(check(&sig, PRINTERS, &k), no_ed25519);
    }
    for (line, alg) in [(6, ML), (7, SLH)] {
        let sig = flip_in_line(&good, line);
        assert_eq!(
            check(&sig, PRINTERS, &k),
            refused(PqSigError::BadSignature(alg))
        );
        let sig = with_line(&good, line, None);
        assert_eq!(check(&sig, PRINTERS, &k), refused(PqSigError::Missing(alg)));
    }
    let minisig: String = good.split_inclusive('\n').take(4).collect();
    assert_eq!(
        check(&minisig, PRINTERS, &k),
        refused(PqSigError::Malformed)
    );
    assert_eq!(check(&good[minisig.len()..], PRINTERS, &k), no_ed25519);
    assert_eq!(check("", PRINTERS, &k), no_ed25519);
    assert_eq!(
        verify_list_signatures(b"{ }", &good, PRINTERS, &k),
        no_ed25519
    );
}

#[test]
fn a_printer_list_and_a_database_never_pass_as_each_other() {
    let k = list_keys();
    assert_eq!(check(&sign_db(LIST), DATABASE, &k), Ok(SIGNED_AT));
    for (sig, list) in [(sign_db(LIST), PRINTERS), (sign_list(LIST), DATABASE)] {
        let read = check(&sig, list, &k);
        assert!(
            matches!(read, Err(ListSigError::WrongFile { .. })),
            "{read:?}"
        );
    }
    for comment in [
        "file:installer/manifest.json",
        "file:installer/manifest.json signed:",
        "file:installer/manifest.json signed:+5",
        "file:installer/manifest.json signed:5 ",
        "file:manifest.json channel:5",
    ] {
        let read = check(&sign_with_comment(LIST, comment), PRINTERS, &k);
        assert!(
            matches!(read, Err(ListSigError::WrongFile { .. })),
            "{comment:?}: {read:?}"
        );
    }
}

/// Even one key pair signing both kinds would not let either list pass as the other.
#[test]
fn a_release_list_and_a_printer_list_never_pass_as_each_other() {
    let k = list_keys();
    let as_release = ReleaseKeys {
        release: k.minisign.clone(),
        release_pq: k.pq.clone(),
        ..keys("other", "other")
    };
    let printer_comment = format!("file:installer/manifest.json signed:{SIGNED_AT}");
    for comment in [channel_trusted_comment("stable"), printer_comment] {
        let minisig = minisig(LIST, &comment);
        let pqsig = PQ_KEY.sign(LIST, &comment);
        assert_eq!(
            check(&format!("{minisig}{pqsig}"), PRINTERS, &k),
            refused(PqSigError::BadSignature(ML))
        );
        let printer = sign_with_comment(LIST, &comment);
        let sigs = ListSignatures {
            minisig: &minisig,
            pqsig: &printer[minisig.len()..],
        };
        assert_eq!(
            verify_channel_signatures(LIST, sigs, "stable", &as_release),
            pq(PqSigError::BadSignature(ML))
        );
    }
}

#[test]
fn a_printer_list_by_other_keys_is_refused() {
    let sig = sign_list(LIST);
    let other = keys("other", "other");
    let k = ListKeys {
        minisign: other.release,
        ..list_keys()
    };
    assert_eq!(
        check(&sig, PRINTERS, &k),
        Err(SignatureError::Ed25519.into())
    );
    let k = ListKeys {
        pq: other.release_pq,
        ..list_keys()
    };
    assert_eq!(check(&sig, PRINTERS, &k), refused(PqSigError::WrongKey(ML)));
    let k = ListKeys {
        pq: "untrusted comment: placeholder\n".into(),
        ..list_keys()
    };
    assert_eq!(check(&sig, PRINTERS, &k), refused(PqSigError::BadKeys));
}

#[test]
fn printer_list_keys_are_complete_and_never_release_keys() {
    let release = keys("channels", "test");
    let good = list_keys();
    assert_eq!(list_keys_problem(&good, &release), None);
    for used in ["channels", "test"] {
        let used = keys(used, "other");
        let minisign = ListKeys {
            minisign: used.release,
            ..good.clone()
        };
        assert!(list_keys_problem(&minisign, &release).is_some());
        // One line of the pair shared is enough.
        let slh = used.release_pq.lines().nth(2).unwrap();
        let pq = ListKeys {
            pq: with_line(&good.pq, 2, Some(slh)).into(),
            ..good.clone()
        };
        assert!(list_keys_problem(&pq, &release).is_some());
    }
    for line in [1, 2] {
        let half = ListKeys {
            pq: with_line(&good.pq, line, None).into(),
            ..good.clone()
        };
        assert!(list_keys_problem(&half, &release).is_some());
    }
}

const APP: &[u8] = b"an app bundle";
const BUNDLE: AppBundle = AppBundle::LinuxX64AppImage;

fn signed_app(version: &str) -> String {
    sign_app(APP, version, "linux-x86_64", "appimage")
}

/// `sig` checked as the update of a 0.2.0 copy to `offered`: when it was signed.
fn check_app(sig: &str, offered: &str) -> Result<u64, AppSigError> {
    let read = verify_app_update(APP.to_vec(), sig, offered, BUNDLE, "0.2.0", &list_keys())?;
    assert_eq!(read.bytes(), APP);
    Ok(read.signed_at())
}

#[test]
fn an_app_update_needs_all_three_signatures() {
    let good = signed_app("0.3.0");
    assert_eq!(check_app(&good, "0.3.0"), Ok(SIGNED_AT));
    let pq = |e| Err(SignatureError::PostQuantum(e).into());
    let no_ed25519 = Err(SignatureError::Ed25519.into());
    assert_eq!(check_app(&flip_in_line(&good, 1), "0.3.0"), no_ed25519);
    for (line, alg) in [(6, ML), (7, SLH)] {
        let sig = flip_in_line(&good, line);
        assert_eq!(check_app(&sig, "0.3.0"), pq(PqSigError::BadSignature(alg)));
        let sig = with_line(&good, line, None);
        assert_eq!(check_app(&sig, "0.3.0"), pq(PqSigError::Missing(alg)));
    }
    let changed = b"an app bundlf".to_vec();
    assert_eq!(
        verify_app_update(changed, &good, "0.3.0", BUNDLE, "0.2.0", &list_keys()),
        Err(SignatureError::Ed25519.into())
    );
}

#[test]
fn an_app_update_is_only_the_version_and_bundle_it_was_signed_as() {
    let wrong = |sig: &str, offered: &str| {
        let read = check_app(sig, offered);
        assert!(
            matches!(read, Err(AppSigError::WrongBundle { .. })),
            "{read:?}"
        );
    };
    // An old genuine bundle offered under a higher version number.
    wrong(&signed_app("0.3.0"), "9.0.0");
    wrong(
        &sign_app(APP, "0.3.0", "linux-aarch64", "appimage"),
        "0.3.0",
    );
    wrong(&sign_app(APP, "0.3.0", "linux-x86_64", "deb"), "0.3.0");
    for comment in [
        "file:installer/app version:0.3.0 target:linux-x86_64 kind:appimage",
        "file:installer/app version:0.3.0 target:linux-x86_64 kind:appimage signed:",
        "file:installer/manifest.json signed:5",
        "file:manifest.json channel:stable",
    ] {
        wrong(&sign_app_comment(APP, comment), "0.3.0");
    }
}

#[test]
fn an_app_update_must_be_newer_than_the_running_copy() {
    for (version, newer) in [
        ("0.2.1", true),
        ("0.10.0", true),
        ("0.3.0-beta.1", true),
        ("0.2.0", false),
        ("0.2.0-beta.1", false),
        ("0.1.9", false),
        ("newest", false),
    ] {
        let read = check_app(&signed_app(version), version);
        let refused = matches!(read, Err(AppSigError::NotNewer { .. }));
        assert_eq!((read.is_ok(), refused), (newer, !newer), "{version}");
    }
}

/// The one key set signs lists and app bundles; the context string alone keeps them apart, even
/// under a comment copied from the other.
#[test]
fn an_app_update_and_a_printer_list_never_pass_as_each_other() {
    let list = "file:installer/manifest.json signed:5";
    let app = "file:installer/app version:0.3.0 target:linux-x86_64 kind:appimage signed:5";
    let bad = SignatureError::PostQuantum(PqSigError::BadSignature(ML));
    assert_eq!(
        check_app(&sign_with_comment(APP, app), "0.3.0"),
        Err(bad.clone().into())
    );
    let sig = sign_app_comment(LIST, list);
    assert_eq!(check(&sig, PRINTERS, &list_keys()), Err(bad.into()));
    let release = format!("{}{}", minisig(APP, app), PQ_KEY.sign(APP, app));
    assert!(check_app(&release, "0.3.0").is_err());
}

#[test]
fn a_copy_takes_only_the_bundle_of_its_platform_and_package() {
    let of =
        |os, arch, package| AppBundle::for_copy(os, arch, package).map(|b| (b.target(), b.kind()));
    let appimage = Some(("linux-x86_64", "appimage"));
    assert_eq!(of("linux", "x86_64", Some("appimage")), appimage);
    assert_eq!(of("linux", "x86_64", None), appimage);
    let arm = Some(("linux-aarch64", "appimage"));
    assert_eq!(of("linux", "aarch64", Some("appimage")), arm);
    let setup = Some(("windows-x86_64", "nsis"));
    assert_eq!(of("windows", "x86_64", Some("nsis")), setup);
    for arch in ["x86_64", "aarch64"] {
        let mac = Some(("darwin-universal", "app"));
        assert_eq!(of("macos", arch, Some("app")), mac);
    }
    for (os, package) in [("linux", "deb"), ("linux", "rpm"), ("windows", "msi")] {
        assert_eq!(of(os, "x86_64", Some(package)), None);
    }
}

/// The compiled-in keys are either still the placeholder, which reads no list and which a
/// release build refuses to compile with, or complete.
#[test]
fn the_built_in_printer_list_keys_are_a_placeholder_or_complete() {
    let problem = list_keys_problem(&PRINTER_LIST_KEYS, &RELEASE_KEYS);
    assert_eq!(problem.is_none(), PRINTER_LIST_KEYS_SET, "{problem:?}");
    if !PRINTER_LIST_KEYS_SET {
        assert!(PRINTER_LIST_KEYS
            .pq
            .starts_with("untrusted comment: placeholder"));
        assert_eq!(PRINTER_LIST_KEYS.pq.lines().count(), 1);
    }
}
