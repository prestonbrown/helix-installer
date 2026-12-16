// SPDX-License-Identifier: GPL-3.0-or-later

use helix_installer_core::facts::Facts;
use helix_installer_core::identify::{
    identify, identify_as, start_state, Identified, StartState, GENERIC_REFUSE_DOC,
};
use helix_installer_core::manifest::Manifest;
use std::path::PathBuf;

fn dir(sub: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(sub)
}

fn manifest() -> Manifest {
    let bytes = std::fs::read(dir("identify_manifest.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn probe(name: &str) -> Facts {
    let bytes = std::fs::read(dir("probes").join(format!("{name}.json"))).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn run(name: &str) -> Identified {
    identify(&manifest(), &probe(name))
}

fn recipe(printer: &str, state: StartState, recipe_id: &str) -> Identified {
    Identified::Recipe {
        printer_id: printer.to_string(),
        state,
        recipe_id: recipe_id.to_string(),
    }
}

fn modded() -> StartState {
    StartState::Modded("moonraker".into())
}

#[test]
fn start_state_precedence() {
    assert_eq!(start_state(&probe("empty")), StartState::Stock);
    assert_eq!(start_state(&probe("k1_simple_af")), modded());
    assert_eq!(
        start_state(&probe("helix_k2")),
        StartState::Helix("1.0.3".into())
    );
    assert_eq!(StartState::Stock.as_fact(), "stock");
    assert_eq!(modded().as_fact(), "modded:moonraker");
    assert_eq!(StartState::Helix("1.0.3".into()).as_fact(), "helix");
}

#[test]
fn k1_rooted_stock_without_moonraker_uses_user_model() {
    assert_eq!(
        run("k1_rooted_stock"),
        recipe("k1", StartState::Stock, "k1_stock")
    );
}

#[test]
fn user_model_with_no_network_facts_picks_the_stock_recipe() {
    let mut f = Facts::new();
    f.insert("user_model".into(), "k1".into());
    assert_eq!(
        identify(&manifest(), &f),
        recipe("k1", StartState::Stock, "k1_stock")
    );
}

#[test]
fn k1_simple_af() {
    assert_eq!(run("k1_simple_af"), recipe("k1", modded(), "k1_simple_af"));
}

#[test]
fn k2_q2_max4_stock() {
    assert_eq!(run("k2_stock"), recipe("k2", StartState::Stock, "k2_stock"));
    assert_eq!(run("q2_stock"), recipe("q2", StartState::Stock, "q2_stock"));
    assert_eq!(
        run("max4_stock"),
        recipe("max4", StartState::Stock, "max4_stock")
    );
}

#[test]
fn mainsailos_pi5() {
    assert_eq!(run("mainsailos_pi5"), recipe("pi5", modded(), "pi_install"));
}

#[test]
fn ad5x_stock_is_refused_with_the_printer_doc() {
    assert_eq!(
        run("ad5x_stock"),
        Identified::Refuse {
            printer_id: Some("ad5x".into()),
            doc: "https://helixscreen.org/guide/install-ad5x/".into(),
            reason: run_reason("ad5x_stock"),
        }
    );
}

fn run_reason(name: &str) -> String {
    match run(name) {
        Identified::Refuse { reason, .. } => {
            assert!(!reason.is_empty());
            reason
        }
        other => panic!("expected Refuse, got {other:?}"),
    }
}

#[test]
fn ad5x_with_zmod() {
    assert_eq!(run("ad5x_zmod"), recipe("ad5x", modded(), "ad5x_zmod"));
}

#[test]
fn ad5m_stock() {
    assert_eq!(
        run("ad5m_stock"),
        recipe("ad5m", StartState::Stock, "ad5m_stock")
    );
}

#[test]
fn installed_helix_gets_the_upgrade_recipe() {
    assert_eq!(
        run("helix_k2"),
        recipe("k2", StartState::Helix("1.0.3".into()), "helix_upgrade")
    );
}

#[test]
fn fact_matching_two_printers_is_ambiguous() {
    assert_eq!(
        run("two_printers"),
        Identified::Ambiguous {
            candidates: vec!["k1".into(), "k2".into()]
        }
    );
}

#[test]
fn unparseable_version_fact_refuses() {
    assert!(matches!(
        run("q2_unknown_version"),
        Identified::Refuse { printer_id: Some(ref p), .. } if p == "q2"
    ));
}

#[test]
fn missing_version_fact_refuses() {
    let mut f = probe("q2_stock");
    f.remove("stock_version");
    assert!(matches!(
        identify(&manifest(), &f),
        Identified::Refuse {
            printer_id: Some(_),
            ..
        }
    ));
}

#[test]
fn nothing_recognized_gets_the_generic_refusal() {
    assert_eq!(
        run("empty"),
        Identified::Refuse {
            printer_id: None,
            doc: "https://helixscreen.org/installation/".into(),
            reason: "printer not recognized".into(),
        }
    );
}

#[test]
fn contains_matches_only_list_facts() {
    // pi5 needs services to contain "mainsail"; a plain string that happens to equal or
    // include it is not a list.
    let mut f = probe("mainsailos_pi5");
    f.insert("services".into(), "mainsail".into());
    assert!(matches!(
        identify(&manifest(), &f),
        Identified::Refuse {
            printer_id: None,
            ..
        }
    ));
    f.insert(
        "services".into(),
        serde_json::json!(["moonraker", "mainsail"]),
    );
    assert!(matches!(
        identify(&manifest(), &f),
        Identified::Recipe { .. }
    ));
}

#[test]
fn exact_does_not_match_a_list_fact() {
    assert!(matches!(
        run("model_is_list"),
        Identified::Refuse {
            printer_id: None,
            ..
        }
    ));
}

#[test]
fn bool_and_number_facts_compare_by_json_text() {
    let mut m = manifest();
    m.printers[0].identify = vec![[(
        "slots".to_string(),
        helix_installer_core::manifest::Cond::Exact("4".into()),
    )]
    .into_iter()
    .collect()];
    let mut f = Facts::new();
    f.insert("slots".into(), serde_json::json!(4));
    assert!(matches!(
        identify(&m, &f),
        Identified::Recipe { ref printer_id, .. } if printer_id == "k1"
    ));
}

#[test]
fn empty_when_never_matches() {
    let mut m = manifest();
    m.printers[0].recipes[0].when.clear();
    m.printers[0].recipes.truncate(1);
    match identify(&m, &probe("k1_rooted_stock")) {
        Identified::Refuse {
            printer_id: Some(p),
            doc,
            reason,
        } => {
            assert_eq!(p, "k1");
            assert_eq!(doc, "https://helixscreen.org/guide/install-k1/");
            assert!(reason.contains("Creality K1"), "{reason}");
        }
        other => panic!("expected Refuse, got {other:?}"),
    }
}

#[test]
fn helix_installed_must_be_a_json_true() {
    let mut f = probe("helix_k2");
    f.insert("helix_installed".into(), "true".into());
    assert_eq!(start_state(&f), modded());
}

#[test]
fn helix_without_version_still_reaches_the_helix_recipe() {
    let mut f = probe("helix_k2");
    f.remove("helix_version");
    assert_eq!(start_state(&f), StartState::Helix(String::new()));
    assert_eq!(
        identify(&manifest(), &f),
        recipe("k2", StartState::Helix(String::new()), "helix_upgrade")
    );
}

#[test]
fn a_picked_model_with_no_facts_gets_its_stock_recipe() {
    assert_eq!(
        identify_as(&manifest(), "k1", &probe("empty")),
        recipe("k1", StartState::Stock, "k1_stock")
    );
}

#[test]
fn a_picked_model_settles_an_ambiguous_printer() {
    assert_eq!(
        identify_as(&manifest(), "k1", &probe("two_printers")),
        recipe("k1", StartState::Stock, "k1_stock")
    );
}

#[test]
fn a_picked_model_the_facts_contradict_is_refused() {
    match identify_as(&manifest(), "k1", &probe("k2_stock")) {
        Identified::Refuse {
            printer_id: Some(p),
            doc,
            reason,
        } => {
            assert_eq!(p, "k1");
            assert_eq!(doc, "https://helixscreen.org/guide/install-k1/");
            assert!(reason.contains("Creality K1"), "{reason}");
        }
        other => panic!("expected Refuse, got {other:?}"),
    }
}

#[test]
fn a_picked_model_missing_from_the_manifest_is_refused() {
    assert_eq!(
        identify_as(&manifest(), "nope", &probe("empty")),
        Identified::Refuse {
            printer_id: None,
            doc: GENERIC_REFUSE_DOC.to_string(),
            reason: "printer not recognized".to_string(),
        }
    );
}

#[test]
fn a_picked_model_still_needs_a_matching_recipe() {
    let mut f = probe("k2_stock");
    f.insert("stock_version".into(), "1.0".into());
    assert!(matches!(
        identify_as(&manifest(), "k2", &f),
        Identified::Refuse { printer_id: Some(ref p), .. } if p == "k2"
    ));
}

fn not_recognized() -> Identified {
    Identified::Refuse {
        printer_id: None,
        doc: GENERIC_REFUSE_DOC.to_string(),
        reason: "printer not recognized".to_string(),
    }
}

#[test]
fn a_picked_model_never_names_a_printer_whose_answers_match_no_model() {
    // A FlashForge reply whose product id the installer does not know: a serial, no model.
    let f: Facts =
        serde_json::from_str(r#"{"flashforge_udp.serial":"SNAD5M0001","serial":"SNAD5M0001"}"#)
            .unwrap();
    // Facts that would pick an AD5X recipe once the model is assumed still refuse.
    let mut helix = f.clone();
    helix.insert("helix_installed".into(), true.into());
    assert_eq!(identify_as(&manifest(), "ad5x", &helix), not_recognized());
    assert_eq!(identify_as(&manifest(), "ad5x", &f), not_recognized());
}

#[test]
fn a_picked_model_never_names_an_unknown_moonraker_host() {
    let f: Facts = serde_json::from_str(
        r#"{"has_moonraker":true,"klipper_hostname":"voron24","cpu_arch":"aarch64"}"#,
    )
    .unwrap();
    assert_eq!(identify_as(&manifest(), "pi5", &f), not_recognized());
    assert_eq!(identify_as(&manifest(), "k1", &f), not_recognized());
}

fn one_printer(rule: serde_json::Value) -> Manifest {
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "artifacts": {}, "recipes": {},
        "printers": [{
            "id": "p", "name": "P", "identify": [rule],
            "recipes": [{"when": {"state": "modded:moonraker"}, "recipe": "r"}],
            "restore": "r", "fallback": {"refuse": true, "doc": "https://d"}
        }]
    }))
    .unwrap()
}

fn matches_p(m: &Manifest, facts: serde_json::Value) -> bool {
    let f: Facts = serde_json::from_value(facts).unwrap();
    matches!(identify(m, &f), Identified::Recipe { ref printer_id, .. } if printer_id == "p")
}

#[test]
fn prefix_matches_the_start_of_a_text_fact_only() {
    let m = one_printer(serde_json::json!({"os_distribution": {"prefix": "Debian GNU/Linux"}}));
    let mr =
        |os: serde_json::Value| serde_json::json!({"has_moonraker": true, "os_distribution": os});
    assert!(matches_p(&m, mr("Debian GNU/Linux 13 (trixie)".into())));
    assert!(matches_p(&m, mr("Debian GNU/Linux".into())));
    assert!(!matches_p(&m, mr("Raspbian Debian GNU/Linux".into())));
    assert!(!matches_p(&m, mr("debian gnu/linux 13".into())));
    assert!(!matches_p(
        &m,
        mr(serde_json::json!(["Debian GNU/Linux 13"]))
    ));
    assert!(!matches_p(&m, serde_json::json!({"has_moonraker": true})));
}

#[test]
fn not_needs_the_fact_and_rejects_the_value_or_list_element() {
    let m = one_printer(serde_json::json!({"klipper_hostname": {"not": "linaro-alip"}}));
    let host =
        |h: serde_json::Value| serde_json::json!({"has_moonraker": true, "klipper_hostname": h});
    assert!(matches_p(&m, host("mainsailos".into())));
    assert!(!matches_p(&m, host("linaro-alip".into())));
    assert!(
        !matches_p(&m, serde_json::json!({"has_moonraker": true})),
        "a missing fact never matches"
    );
    let m = one_printer(serde_json::json!({"klipper_objects": {"not": "led chamber_light"}}));
    let objs =
        |o: serde_json::Value| serde_json::json!({"has_moonraker": true, "klipper_objects": o});
    assert!(matches_p(&m, objs(serde_json::json!(["mcu", "probe"]))));
    assert!(!matches_p(
        &m,
        objs(serde_json::json!(["mcu", "led chamber_light"]))
    ));
}

#[test]
fn prefix_and_not_round_trip_through_serde() {
    let rule = serde_json::json!({"a": {"prefix": "x"}, "b": {"not": "y"}});
    let m = one_printer(rule.clone());
    let back = serde_json::to_value(&m.printers[0].identify[0]).unwrap();
    assert_eq!(back, rule);
}

fn with_refused_and_generic() -> Manifest {
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "artifacts": {}, "recipes": {"r": []},
        "printers": [
            {
                "id": "generic", "name": "Klipper host", "identify": [{"cpu_model": {"prefix": "BigTreeTech"}}],
                "recipes": [{"when": {"state": "modded:moonraker"}, "recipe": "r"}],
                "restore": "r", "fallback": {"refuse": true, "doc": "https://d/generic"}
            },
            {
                "id": "sovol", "name": "Sovol SV08", "refused": true,
                "identify": [{"klipper_objects": {"contains": "probe_pressure"}}],
                "recipes": [], "fallback": {"refuse": true, "doc": "https://d/sovol"}
            }
        ]
    }))
    .unwrap()
}

#[test]
fn a_refused_printer_wins_over_every_other_match() {
    let m = with_refused_and_generic();
    let f: Facts = serde_json::from_value(serde_json::json!({
        "has_moonraker": true, "cpu_model": "BigTreeTech CB1", "klipper_objects": ["probe_pressure"]
    }))
    .unwrap();
    for got in [identify(&m, &f), identify_as(&m, "generic", &f)] {
        match got {
            Identified::Refuse {
                printer_id,
                doc,
                reason,
            } => {
                assert_eq!(printer_id.as_deref(), Some("sovol"));
                assert_eq!(doc, "https://d/sovol");
                assert!(reason.contains("Sovol SV08"), "{reason}");
            }
            other => panic!("expected the Sovol refusal, got {other:?}"),
        }
    }
    let mut plain = f.clone();
    plain.insert("klipper_objects".into(), serde_json::json!(["probe"]));
    assert!(matches!(identify(&m, &plain), Identified::Recipe { .. }));
}

#[test]
fn a_picked_refused_model_is_refused_with_its_doc() {
    let m = with_refused_and_generic();
    assert!(matches!(
        identify_as(&m, "sovol", &Facts::new()),
        Identified::Refuse { doc, .. } if doc == "https://d/sovol"
    ));
}

#[test]
fn restore_follows_the_facts_when_it_is_chosen_by_them() {
    use helix_installer_core::identify::restore_for;
    let m: Manifest = serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "artifacts": {},
        "recipes": {"a": [], "b": [], "c": []},
        "printers": [
            {"id": "one", "name": "One", "identify": [{"model": "one"}], "recipes": [],
             "restore": "c", "fallback": {"refuse": true, "doc": "https://d"}},
            {"id": "two", "name": "Two", "identify": [{"model": "two"}], "recipes": [],
             "restore": [
                {"when": {"os_distribution": {"prefix": "Forge-X"}}, "recipe": "a"},
                {"when": {"klipper_objects": {"contains": "zmod"}}, "recipe": "b"}
             ],
             "fallback": {"refuse": true, "doc": "https://d"}}
        ]
    }))
    .unwrap();
    let f = |v: serde_json::Value| -> Facts { serde_json::from_value(v).unwrap() };
    assert_eq!(restore_for(&m, "one", &Facts::new()).as_deref(), Some("c"));
    assert_eq!(
        restore_for(
            &m,
            "two",
            &f(serde_json::json!({"os_distribution": "Forge-X 1.4.2"}))
        )
        .as_deref(),
        Some("a")
    );
    assert_eq!(
        restore_for(
            &m,
            "two",
            &f(serde_json::json!({"klipper_objects": ["zmod"]}))
        )
        .as_deref(),
        Some("b")
    );
    assert_eq!(restore_for(&m, "two", &Facts::new()), None);
    assert_eq!(restore_for(&m, "nope", &Facts::new()), None);
}

#[test]
fn a_last_resort_printer_matches_only_when_no_other_does() {
    let m: Manifest = serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "artifacts": {}, "recipes": {"r": []},
        "printers": [
            {"id": "generic", "name": "Klipper host", "last_resort": true,
             "identify": [{"cpu_model": ""}],
             "recipes": [{"when": {"state": "modded:moonraker"}, "recipe": "r"}],
             "restore": "r", "fallback": {"refuse": true, "doc": "https://d/g"}},
            {"id": "qidi", "name": "QIDI", "identify": [{"klipper_hostname": "linaro-alip"}],
             "recipes": [{"when": {"state": "modded:moonraker"}, "recipe": "r"}],
             "restore": "r", "fallback": {"refuse": true, "doc": "https://d/q"}}
        ]
    }))
    .unwrap();
    let f = |v: serde_json::Value| -> Facts { serde_json::from_value(v).unwrap() };
    let qidi = f(
        serde_json::json!({"has_moonraker": true, "cpu_model": "", "klipper_hostname": "linaro-alip"}),
    );
    let voron =
        f(serde_json::json!({"has_moonraker": true, "cpu_model": "", "klipper_hostname": "voron"}));
    assert!(
        matches!(identify(&m, &qidi), Identified::Recipe { ref printer_id, .. } if printer_id == "qidi")
    );
    assert!(
        matches!(identify(&m, &voron), Identified::Recipe { ref printer_id, .. } if printer_id == "generic")
    );
    assert!(matches!(
        identify_as(&m, "generic", &qidi),
        Identified::Refuse { printer_id: Some(ref p), .. } if p == "generic"
    ));
    assert!(matches!(
        identify_as(&m, "generic", &voron),
        Identified::Recipe { .. }
    ));
}

fn refusal_reason(got: Identified) -> String {
    match got {
        Identified::Refuse { reason, .. } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn update_only_and_refused() -> Manifest {
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0", "artifacts": {}, "recipes": {"u": []},
        "printers": [
            {
                "id": "k1", "name": "Creality K1", "identify": [{"cpu_arch": "mips"}],
                "recipes": [{"when": {"state": "helix"}, "recipe": "u"}],
                "fallback": {"refuse": true, "doc": "https://d/k1"}
            },
            {
                "id": "neptune", "name": "Elegoo Neptune 4", "refused": true,
                "identify": [{"klipper_hostname": "neptune", "cpu_arch": "aarch64"}],
                "recipes": [], "fallback": {"refuse": true, "doc": "https://d/n4"}
            },
            {
                "id": "kobra", "name": "Anycubic Kobra", "refused": true,
                "identify": [{"klipper_objects": {"contains": "kobra_box"}, "cpu_arch": "armv7l"}],
                "recipes": [], "fallback": {"refuse": true, "doc": "https://d/kobra"}
            },
            {
                "id": "sovol", "name": "Sovol SV08", "refused": true,
                "identify": [{"klipper_hostname": "sovol"}],
                "recipes": [], "fallback": {"refuse": true, "doc": "https://d/sovol"}
            }
        ]
    }))
    .unwrap()
}

fn facts(v: serde_json::Value) -> Facts {
    serde_json::from_value(v).unwrap()
}

#[test]
fn a_printer_the_list_can_only_update_says_so_in_plain_words() {
    let m = update_only_and_refused();
    let got = identify(
        &m,
        &facts(serde_json::json!({"has_moonraker": true, "cpu_arch": "mips"})),
    );
    let Identified::Refuse { doc, reason, .. } = got else {
        panic!("expected a refusal, got {got:?}");
    };
    assert_eq!(doc, "https://d/k1");
    assert_eq!(
        reason,
        "the installer can update HelixScreen on this printer, but can't do a first install yet"
    );
    assert!(!reason.contains("recipe"), "{reason}");
}

#[test]
fn a_refusal_puts_a_or_an_before_the_model_name_as_it_is_said() {
    let m = update_only_and_refused();
    let r = |f| refusal_reason(identify(&m, &facts(f)));
    assert_eq!(
        r(serde_json::json!({"klipper_hostname": "neptune", "cpu_arch": "aarch64"})),
        "this installer cannot put HelixScreen on an Elegoo Neptune 4"
    );
    assert_eq!(
        r(serde_json::json!({"klipper_hostname": "sovol"})),
        "this installer cannot put HelixScreen on a Sovol SV08"
    );
    // Partly matching a refused printer names it the same way.
    let partial = r(serde_json::json!({"klipper_objects": ["kobra_box"]}));
    assert!(
        partial.contains("tell it apart from an Anycubic Kobra"),
        "{partial}"
    );
    // Picking a model the printer is not.
    let picked = refusal_reason(identify_as(
        &m,
        "k1",
        &facts(serde_json::json!({"klipper_hostname": "neptune", "cpu_arch": "aarch64"})),
    ));
    assert!(picked.contains("an Elegoo Neptune 4"), "{picked}");
}

/// Two printers share a macro; one is told apart by an object it carries, the other by the
/// lack of that object, and a refused guard names the one whose objects are unknown.
fn shared_macro_manifest() -> Manifest {
    let printer = |id: &str, identify: serde_json::Value, recipe: &str| {
        serde_json::json!({
            "id": id, "name": id, "identify": identify,
            "recipes": [{ "when": { "state": "modded:moonraker" }, "recipe": recipe }],
            "fallback": { "refuse": true, "doc": "https://example.test/doc" }
        })
    };
    let step = serde_json::json!([{ "type": "info", "text": "x" }]);
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "min_app_version": "0.1.0",
        "printers": [
            printer("with_ifs", serde_json::json!([{ "klipper_objects": { "contains_all": ["macro", "ifs"] } }]), "a"),
            printer("no_ifs", serde_json::json!([{ "klipper_objects": { "contains": "macro", "without": ["ifs"] } }]), "b"),
            printer("udp", serde_json::json!([{ "flashforge_udp.model": "X", "klipper_objects": { "lacks": "macro" } }]), "c"),
        ],
        "artifacts": {}, "recipes": { "a": step, "b": step, "c": step }
    }))
    .unwrap()
}

fn objects(list: &[&str]) -> Facts {
    serde_json::from_value(serde_json::json!({ "has_moonraker": true, "klipper_objects": list }))
        .unwrap()
}

#[test]
fn a_contains_condition_can_exclude_objects_that_name_another_printer() {
    let m = shared_macro_manifest();
    assert_eq!(
        identify(&m, &objects(&["macro", "ifs"])),
        recipe("with_ifs", modded(), "a")
    );
    assert_eq!(
        identify(&m, &objects(&["macro"])),
        recipe("no_ifs", modded(), "b")
    );
}

#[test]
fn a_lacks_condition_matches_a_printer_that_reports_nothing_for_the_fact() {
    let m = shared_macro_manifest();
    let mut f: Facts = serde_json::from_value(
        serde_json::json!({ "has_moonraker": true, "flashforge_udp.model": "X" }),
    )
    .unwrap();
    assert_eq!(identify(&m, &f), recipe("udp", modded(), "c"));
    f.insert("klipper_objects".into(), serde_json::json!(["macro"]));
    assert_ne!(identify(&m, &f), recipe("udp", modded(), "c"));
}

#[test]
fn a_lacks_rule_does_not_turn_every_other_printer_into_a_partial_match_of_a_refused_one() {
    let mut m = shared_macro_manifest();
    let udp = m.printers.iter_mut().find(|p| p.id == "udp").unwrap();
    udp.refused = true;
    udp.recipes.clear();
    assert!(matches!(
        identify(&m, &objects(&["extruder"])),
        Identified::Refuse {
            printer_id: None,
            ..
        }
    ));
}

#[test]
fn not_prefix_needs_a_text_fact_that_starts_otherwise() {
    let m = one_printer(serde_json::json!({"os_distribution": {"not_prefix": "Buildroot"}}));
    let mr =
        |os: serde_json::Value| serde_json::json!({"has_moonraker": true, "os_distribution": os});
    assert!(matches_p(&m, mr("OpenWrt 21.02-SNAPSHOT".into())));
    assert!(matches_p(&m, mr("buildroot 2026.02".into())));
    assert!(!matches_p(&m, mr("Buildroot 2026.02".into())));
    assert!(!matches_p(&m, mr("Buildroot".into())));
    assert!(!matches_p(&m, mr(serde_json::json!(["OpenWrt"]))));
    assert!(
        !matches_p(&m, serde_json::json!({"has_moonraker": true})),
        "a missing fact never matches"
    );
}
