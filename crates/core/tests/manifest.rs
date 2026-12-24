// SPDX-License-Identifier: GPL-3.0-or-later

use helix_installer_core::manifest::{
    verify_and_parse, Cond, Manifest, ManifestCache, ManifestError, PlatformSel, Probe, Step,
    WaitTarget,
};
use helix_installer_core::manifest_sig::{ListSigError, SignatureError};
use helix_installer_core::version::FwVersion;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[path = "support/printer_list.rs"]
mod printer_list;
use printer_list::{list_keys, sign_list, sign_list_at, SIGNED_AT};

const DAY: u64 = 24 * 60 * 60;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn manifest_bytes() -> Vec<u8> {
    std::fs::read(fixture("manifest_min.json")).unwrap()
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn with_min_version(v: &str) -> Vec<u8> {
    String::from_utf8(manifest_bytes())
        .unwrap()
        .replace(
            "\"min_app_version\": \"0.1.0\"",
            &format!("\"min_app_version\": \"{v}\""),
        )
        .into_bytes()
}

#[test]
fn good_signature_parses() {
    let bytes = manifest_bytes();
    let m = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap();
    assert_eq!(m.manifest_version, 1);
    assert_eq!(m.printers[0].id, "ad5m");
    assert_eq!(m.recipes["ad5m_forge_x"].len(), 9);
    assert!(m.printers[0].verified.is_some());
}

#[test]
fn flipped_byte_is_bad_signature() {
    let mut bytes = manifest_bytes();
    let sig = sign_list(&bytes);
    bytes[10] ^= 0x01;
    assert_eq!(
        verify_and_parse(&bytes, &sig, &list_keys(), "0.1.0").unwrap_err(),
        ManifestError::BadSignature(ListSigError::Signature(SignatureError::Ed25519))
    );
}

#[test]
fn garbage_signature_is_bad_signature() {
    let bytes = manifest_bytes();
    assert_eq!(
        verify_and_parse(&bytes, "not a signature", &list_keys(), "0.1.0").unwrap_err(),
        ManifestError::BadSignature(ListSigError::Signature(SignatureError::Ed25519))
    );
}

#[test]
fn newer_min_app_version_is_too_new() {
    let bytes = with_min_version("0.2.0");
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.9").unwrap_err();
    assert_eq!(
        err,
        ManifestError::TooNew {
            min_app_version: "0.2.0".into()
        }
    );
    let ok = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.2.0");
    assert!(ok.is_ok());
}

#[test]
fn too_new_wins_over_unknown_step_types() {
    let text = String::from_utf8(with_min_version("9.0.0"))
        .unwrap()
        .replace("\"type\": \"info\"", "\"type\": \"from_the_future\"");
    let bytes = text.into_bytes();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap_err();
    assert!(matches!(err, ManifestError::TooNew { .. }));
}

#[test]
fn unknown_step_type_is_malformed() {
    let text = String::from_utf8(manifest_bytes())
        .unwrap()
        .replace("\"type\": \"info\"", "\"type\": \"reformat_everything\"");
    let bytes = text.into_bytes();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap_err();
    assert!(matches!(err, ManifestError::Malformed(_)), "{err:?}");
}

#[test]
fn bad_version_range_is_malformed() {
    let text = String::from_utf8(manifest_bytes())
        .unwrap()
        .replace(">=1.0 <2.0", "banana");
    let bytes = text.into_bytes();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap_err();
    assert!(matches!(err, ManifestError::Malformed(_)), "{err:?}");
}

fn parsed() -> Manifest {
    let bytes = manifest_bytes();
    verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap()
}

#[test]
fn cond_type_follows_the_key() {
    let m = parsed();
    let rule = &m.printers[0].identify[0];
    assert!(matches!(&rule["ssh_banner"], Cond::Exact(s) if s == "Forge-X"));
    match &rule["fw_version"] {
        Cond::Range(r) => {
            assert!(r.matches(&FwVersion::parse("1.5").unwrap()));
            assert!(!r.matches(&FwVersion::parse("2.0").unwrap()));
        }
        other => panic!("expected Range, got {other:?}"),
    }
    assert!(matches!(
        &m.printers[0].identify[1]["plugins"],
        Cond::Contains { contains, .. } if contains == "klipper"
    ));
    assert!(matches!(
        &m.printers[0].recipes[0].when["fw_version"],
        Cond::Range(_)
    ));
}

#[test]
fn steps_deserialize_into_their_variants() {
    let m = parsed();
    let steps = &m.recipes["ad5m_forge_x"];
    assert!(matches!(steps[1].probe(), Some(Probe::Moonraker { .. })));
    assert!(matches!(steps[2].probe(), Some(Probe::Ssh { fact, .. }) if fact == "arch"));
    assert!(matches!(
        &steps[5],
        Step::WaitFor {
            target: WaitTarget::Port(22),
            ..
        }
    ));
    assert!(matches!(&steps[7], Step::SshRun { commits: true, .. }));
    assert!(matches!(
        &steps[8],
        Step::HelixInstall {
            platform: PlatformSel::FromArch { .. },
            ..
        }
    ));
    assert!(matches!(&steps[0], Step::Info { commits: false, .. }));
}

#[test]
fn manifest_round_trips_through_json() {
    let m = parsed();
    let again: Manifest = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
    assert_eq!(again.printers[0].identify.len(), 2);
    assert!(matches!(
        &again.printers[0].identify[0]["fw_version"],
        Cond::Range(_)
    ));
    assert!(matches!(
        &again.printers[0].identify[1]["plugins"],
        Cond::Contains { contains, .. } if contains == "klipper"
    ));
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn cache(dir: &std::path::Path) -> ManifestCache {
    ManifestCache::new(dir.to_path_buf(), &list_keys(), "0.1.0")
}

#[test]
fn cache_honours_the_30_day_limit() {
    let td = tempdir();
    let dir = td.path().to_path_buf();
    let bytes = manifest_bytes();
    let c = cache(&dir);
    c.store(&bytes, &sign_list(&bytes), at(1_000_000)).unwrap();
    assert!(c.load(at(1_000_000 + 29 * DAY)).is_some());
    assert!(c.load(at(1_000_000 + 30 * DAY + 1)).is_none());
    assert!(c.load(at(1_000_000 + 30 * DAY)).is_none());
}

#[test]
fn cache_rejects_a_time_in_the_future() {
    let td = tempdir();
    let dir = td.path().to_path_buf();
    let bytes = manifest_bytes();
    let c = cache(&dir);
    c.store(&bytes, &sign_list(&bytes), at(2_000_000)).unwrap();
    assert!(c.load(at(1_000_000)).is_none());
}

#[test]
fn cache_reverifies_the_signature() {
    let td = tempdir();
    let dir = td.path().to_path_buf();
    let bytes = manifest_bytes();
    let c = cache(&dir);
    c.store(&bytes, &sign_list(&bytes), at(1_000_000)).unwrap();
    let mut tampered = bytes.clone();
    tampered[10] ^= 0x01;
    std::fs::write(dir.join("manifest.json"), tampered).unwrap();
    assert!(c.load(at(1_000_000 + DAY)).is_none());
}

#[test]
fn a_list_signed_before_the_cached_one_is_refused_however_old_the_cache_is() {
    let td = tempdir();
    let c = cache(td.path());
    let bytes = manifest_bytes();
    let accept = |signed, now| {
        c.accept(bytes.clone(), sign_list_at(&bytes, signed), at(now))
            .map(|m| m.manifest.signed_at)
    };
    assert_eq!(accept(SIGNED_AT, 1_000_000), Ok(SIGNED_AT));
    let later = 1_000_000 + 90 * DAY;
    assert_eq!(
        accept(SIGNED_AT - 1, later),
        Err(ManifestError::BadSignature(ListSigError::Older))
    );
    assert_eq!(accept(SIGNED_AT, later), Ok(SIGNED_AT));
    assert_eq!(accept(SIGNED_AT + 1, later), Ok(SIGNED_AT + 1));
    assert!(accept(SIGNED_AT, later).is_err());

    // A saved copy whose signatures fail proves nothing about when a list was signed.
    std::fs::write(td.path().join("manifest.json.sig"), "damaged").unwrap();
    assert_eq!(accept(SIGNED_AT - 1, later), Ok(SIGNED_AT - 1));
}

#[test]
fn empty_cache_loads_nothing() {
    assert!(cache(tempdir().path()).load(at(1)).is_none());
}

fn malformed_after(from: &str, to: &str) {
    let text = String::from_utf8(manifest_bytes()).unwrap();
    assert!(text.contains(from), "fixture lacks {from:?}");
    let bytes = text.replacen(from, to, 1).into_bytes();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "0.1.0").unwrap_err();
    assert!(
        matches!(err, ManifestError::Malformed(_)),
        "{to:?}: {err:?}"
    );
}

#[test]
fn unknown_fields_are_malformed() {
    malformed_after("\"id\": \"ad5m\",", "\"id\": \"ad5m\", \"surprise\": 1,");
    malformed_after(
        "\"type\": \"info\",",
        "\"type\": \"info\", \"surprise\": 1,",
    );
    malformed_after("\"sha256\"", "\"extra\": 1, \"sha256\"");
    malformed_after(
        "\"contains\": \"klipper\"",
        "\"contains\": \"klipper\", \"extra\": 1",
    );
    malformed_after("\"by\": ", "\"extra\": 1, \"by\": ");
}

#[test]
fn misspelled_commits_is_malformed() {
    malformed_after("\"commits\": true", "\"commit\": true");
    malformed_after(
        "\"moonraker\": \"printer_info\"",
        "\"moonraker\": \"printer_info\", \"commit\": true",
    );
    malformed_after("\"fact\": \"arch\"", "\"fact\": \"arch\", \"extra\": 1");
}

#[test]
fn unknown_field_in_platform_selector_is_malformed() {
    malformed_after(
        "\"from_arch\": { \"armv7l\": \"pi32\" }",
        "\"from_arch\": { \"armv7l\": \"pi32\" }, \"x\": 1",
    );
}

#[test]
fn probe_with_two_shapes_is_malformed() {
    malformed_after(
        "\"moonraker\": \"printer_info\"",
        "\"moonraker\": \"printer_info\", \"tcp_port\": 22",
    );
    malformed_after(
        "\"ssh\": \"uname -m\", \"fact\": \"arch\"",
        "\"ssh\": \"uname -m\"",
    );
}

#[test]
fn failed_store_keeps_the_previous_cache() {
    let td = tempdir();
    let dir = td.path().to_path_buf();
    let bytes = manifest_bytes();
    let c = cache(&dir);
    c.store(&bytes, &sign_list(&bytes), at(1_000_000)).unwrap();

    let newer = with_min_version("0.1.0")
        .into_iter()
        .chain(*b"\n")
        .collect::<Vec<u8>>();
    std::fs::remove_file(dir.join("manifest.fetched_at")).unwrap();
    std::fs::create_dir(dir.join("manifest.fetched_at")).unwrap();
    assert!(c.store(&newer, &sign_list(&newer), at(1_000_100)).is_err());
    std::fs::remove_dir(dir.join("manifest.fetched_at")).unwrap();
    std::fs::write(dir.join("manifest.fetched_at"), "1000000").unwrap();
    // The signature file and manifest are replaced as a pair; the old pair would also verify.
    assert!(c.load(at(1_000_000 + DAY)).is_some());
}

/// Regenerates the committed test keypair: `cargo test -p helix_installer_core --test manifest -- --ignored regenerate`.
#[test]
#[ignore]
fn regenerate_test_keypair() {
    let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    std::fs::write(
        fixture("test_key.pub"),
        kp.pk.to_box().unwrap().into_string(),
    )
    .unwrap();
    std::fs::write(
        fixture("test_key.sec"),
        kp.sk.to_box(None).unwrap().into_string(),
    )
    .unwrap();
}

#[test]
fn cache_hands_back_the_signed_bytes_it_verified() {
    let td = tempdir();
    let dir = td.path().to_path_buf();
    let bytes = manifest_bytes();
    let sig = sign_list(&bytes);
    let c = cache(&dir);
    c.store(&bytes, &sig, at(1_000_000)).unwrap();
    let signed = c.load_signed(at(1_000_000 + DAY)).unwrap();
    assert_eq!(signed.bytes, bytes);
    assert_eq!(signed.sig, sig);
    assert_eq!(signed.manifest.min_app_version, "0.1.0");
    assert!(c.load_signed(at(1_000_000 + 31 * DAY)).is_none());
}

#[test]
fn an_install_step_cannot_both_update_and_uninstall() {
    let m = serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "printers": [], "artifacts": {},
        "recipes": { "r": [{ "type": "helix_install", "platform": "pi", "update": true, "uninstall": true }] }
    });
    let bytes = serde_json::to_vec(&m).unwrap();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "1.0.0").unwrap_err();
    assert!(
        matches!(&err, ManifestError::Malformed(m) if m.contains("both update and uninstall")),
        "{err:?}"
    );
}

#[test]
fn a_require_step_needs_exactly_one_of_range_and_equals() {
    for step in [
        serde_json::json!({ "type": "require", "fact": "f", "doc": "https://d" }),
        serde_json::json!({ "type": "require", "fact": "f", "range": ">=1", "equals": "yes", "doc": "https://d" }),
    ] {
        let m = serde_json::json!({
            "manifest_version": 1, "min_app_version": "0.1.0", "printers": [], "artifacts": {},
            "recipes": { "r": [step] }
        });
        let bytes = serde_json::to_vec(&m).unwrap();
        let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "1.0.0").unwrap_err();
        assert!(
            matches!(&err, ManifestError::Malformed(m) if m.contains("exactly one of range and equals")),
            "{err:?}"
        );
    }
}

#[test]
fn a_dry_run_cannot_be_an_uninstall() {
    let m = serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "printers": [], "artifacts": {},
        "recipes": { "r": [{ "type": "helix_install", "platform": "pi", "dry_run": true, "uninstall": true }] }
    });
    let bytes = serde_json::to_vec(&m).unwrap();
    let err = verify_and_parse(&bytes, &sign_list(&bytes), &list_keys(), "1.0.0").unwrap_err();
    assert!(
        matches!(&err, ManifestError::Malformed(m) if m.contains("dry run")),
        "{err:?}"
    );
}

#[test]
fn a_serial_flash_step_and_a_serial_probe_parse() {
    let step: Step = serde_json::from_value(serde_json::json!({
        "type": "serial_flash", "asset": "helixscreen-esp32-ktouch-{tag}.zip", "chip": "esp32s3",
        "flash_mb": 16, "keep": ["nvs", "cfg"], "channel": "beta", "update": true, "commits": true
    }))
    .unwrap();
    assert_eq!(step.type_name(), "serial_flash");
    assert!(step.commits());
    assert!(step.acts_on_printer());
    assert!(step.is_idempotent());
    assert_eq!(step.shape_error(), None);
    let probe: Step =
        serde_json::from_value(serde_json::json!({"type": "probe", "serial": "esp32"})).unwrap();
    assert!(matches!(probe.probe(), Some(Probe::Serial { .. })));
    let both: Step = serde_json::from_value(
        serde_json::json!({"type": "probe", "serial": "esp32", "tcp_port": 22, "fact": "x"}),
    )
    .unwrap();
    assert!(both.probe().is_none());
}

#[test]
fn a_serial_flash_step_with_unknown_fields_is_rejected() {
    let r: Result<Step, _> = serde_json::from_value(serde_json::json!({
        "type": "serial_flash", "asset": "a.zip", "chip": "esp32s3", "flash_mb": 16,
        "erase": true
    }));
    assert!(r.is_err());
}

/// k1_stock as a real run saved it (its run's own manifest copy), and the recipe hash that run
/// stored. A run resumes only while the hash of its saved recipe still comes out the same, so a
/// new step field must not change how the steps that do not use it serialize.
#[test]
fn a_saved_runs_recipe_still_hashes_as_it_did_when_the_run_was_saved() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/recipe_k1_stock_saved.json");
    let steps: Vec<Step> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        helix_installer_core::run_state::recipe_sha256(&steps),
        "ec453ef2b0ac65ae4325593ec680a918088563297adc1aa4998a1d54de7c16e2"
    );
}

#[test]
fn a_wait_reports_how_long_it_usually_takes() {
    let step = |extra: serde_json::Value| {
        let mut v = serde_json::json!({"type": "wait_for", "target": "moonraker", "timeout_s": 900, "message": "w"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value::<Step>(v).unwrap()
    };
    assert_eq!(
        step(serde_json::json!({"expected_s": 240})).expected_s(),
        Some(240)
    );
    assert_eq!(step(serde_json::json!({})).expected_s(), None);
}

/// A printer that could be several models is named by them all, sharing their common leading
/// words, so a 5M Pro is never named a 5M.
#[test]
fn models_are_named_together_sharing_their_leading_words() {
    use helix_installer_core::manifest::models_name;
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        models_name(&names(&[
            "FlashForge Adventurer 5M",
            "FlashForge Adventurer 5M Pro"
        ])),
        "FlashForge Adventurer 5M or 5M Pro"
    );
    assert_eq!(
        models_name(&names(&["Creality K1", "Creality K1C", "Creality K1 Max"])),
        "Creality K1, K1C or K1 Max"
    );
    assert_eq!(
        models_name(&names(&["Creality K1", "Sovol SV08"])),
        "Creality K1 or Sovol SV08"
    );
    assert_eq!(models_name(&names(&["Creality K1"])), "Creality K1");
}
