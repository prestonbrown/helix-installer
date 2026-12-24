// SPDX-License-Identifier: GPL-3.0-or-later

//! Naming a printer's model from HelixScreen's printer database. The `fixtures/detect` printers
//! are real ones, their Moonraker answers trimmed to what detection reads.

use helix_installer_core::detect::{
    detect, has_pattern, is_plain_image_name, knows_heuristic, model, HardwareData, Model,
};
use helix_installer_core::discovery::{config_facts, probe_host, CONFIG_QUERY};
use helix_installer_core::facts::Facts;
use helix_installer_core::printer_db::{self, bundled, PrinterDb};
use helix_installer_core::transport::fake::FakeMoonraker;
use helix_installer_core::transport::Host;
use serde_json::{json, Value};
use std::path::PathBuf;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/detect")
        .join(name)
}

/// What discovery learns from the captured printer `name`, asked through the same calls it
/// makes on the network.
async fn discovered(name: &str) -> Facts {
    let raw: Value =
        serde_json::from_slice(&std::fs::read(fixture_path(&format!("{name}.json"))).unwrap())
            .unwrap();
    let mr = FakeMoonraker::new();
    let addr = "192.0.2.10";
    mr.set_printer_info(addr, raw["printer_info"].clone());
    mr.set_system_info(addr, raw["system_info"].clone());
    mr.set_objects_list(addr, raw["objects_list"].clone());
    mr.set_json(addr, CONFIG_QUERY, raw["config_query"].clone());
    probe_host(&mr, &Host::new(addr)).await.unwrap()
}

fn shown(name: &str, image: &str) -> Option<Model> {
    Some(Model {
        name: name.into(),
        image: Some(image.into()),
    })
}

#[tokio::test]
async fn a_voron_2_4_on_a_generic_host_is_named_by_its_gantry() {
    let f = discovered("voron24_afc").await;
    assert_eq!(model(bundled(), &f), shown("Voron 2.4", "voron-v2.png"));
}

#[tokio::test]
async fn a_voron_v0_is_named() {
    let f = discovered("voron_v0").await;
    assert_eq!(model(bundled(), &f), shown("Voron 0.2", "voron-v0.png"));
}

#[tokio::test]
async fn a_centauri_carbon_with_moonraker_on_the_web_port_is_named() {
    let f = discovered("centauri_carbon_cosmos").await;
    assert_eq!(
        model(bundled(), &f),
        shown("Elegoo Centauri Carbon", "elegoo-centauri-carbon.png")
    );
}

#[tokio::test]
async fn an_ad5m_pro_on_forge_x_is_named() {
    let f = discovered("ad5m_pro_forgex").await;
    assert_eq!(
        model(bundled(), &f),
        shown(
            "FlashForge Adventurer 5M Pro (ForgeX)",
            "flashforge-adventurer-5m-pro.png"
        )
    );
}

#[tokio::test]
async fn a_klipper_host_in_error_with_no_objects_shows_no_model() {
    let f = discovered("pi3_klipper_error").await;
    // Its CPU alone scores a low guess; that is below the floor.
    let guess = detect(bundled(), &HardwareData::from_facts(&f)).unwrap();
    assert!(guess.confidence < 70, "{guess:?}");
    assert_eq!(model(bundled(), &f), None);
}

/// The Qidi Q2 and Qidi Plus 4 entries as they stood when this Q2 was captured.
fn qidi_pair() -> PrinterDb {
    printer_db::parse(&std::fs::read(fixture_path("qidi_q2_plus4_db.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn a_q2_that_scores_level_with_the_plus_4_shows_no_model() {
    let f = discovered("qidi_q2").await;
    let d = detect(&qidi_pair(), &HardwareData::from_facts(&f)).unwrap();
    assert!(d.ambiguous, "{d:?}");
    assert!(d.confidence >= 70, "{d:?}");
    assert_eq!(model(&qidi_pair(), &f), None);
}

#[tokio::test]
async fn a_stock_q2_is_named_a_q2_by_the_bundled_database() {
    // The Plus 4 entry excludes probe_air, which only QIDI's Q2 generation ships.
    let f = discovered("qidi_q2").await;
    assert_eq!(model(bundled(), &f), shown("Qidi Q2", "qidi-q2.png"));
}

#[tokio::test]
async fn the_config_query_adds_kinematics_bed_and_mcu() {
    let f = discovered("voron24_afc").await;
    assert_eq!(f["klipper_kinematics"], json!("corexy"));
    assert_eq!(f["mcu_chip"], json!("stm32h723xx"));
    assert_eq!(f["build_volume"]["x_min"], json!(-7.0));
    assert_eq!(f["build_volume"]["x_max"], json!(300.0));
    assert_eq!(f["os_codename"], json!("trixie"));
}

#[tokio::test]
async fn a_long_kinematics_mcu_or_os_name_is_cut_before_it_is_kept() {
    let mr = FakeMoonraker::new();
    let addr = "192.0.2.12";
    let long = "é".repeat(5000);
    mr.set_printer_info(addr, json!({"hostname": "printer"}));
    mr.set_system_info(
        addr,
        json!({"system_info": {"distribution": {"codename": long}}}),
    );
    mr.set_json(
        addr,
        CONFIG_QUERY,
        json!({"status": {
            "configfile": {"settings": {"printer": {"kinematics": long}}},
            "mcu": {"mcu_constants": {"MCU": long}},
        }}),
    );
    let f = probe_host(&mr, &Host::new(addr)).await.unwrap();
    for key in ["klipper_kinematics", "mcu_chip", "os_codename"] {
        assert_eq!(f[key], json!("é".repeat(128)), "{key}");
    }
}

#[tokio::test]
async fn a_config_answer_alone_is_no_printer() {
    let mr = FakeMoonraker::new();
    mr.set_json(
        "192.0.2.11",
        CONFIG_QUERY,
        json!({"status": {"configfile": {"settings": {"printer": {"kinematics": "corexy"}}}}}),
    );
    assert_eq!(probe_host(&mr, &Host::new("192.0.2.11")).await, None);
}

#[test]
fn a_declared_bed_reads_from_the_firmware_macro_even_as_text() {
    let f = config_facts(&json!({"status": {"configfile": {"settings": {
        "stepper_x": {"position_min": -5.0, "position_max": 360.0},
        "stepper_y": {"position_min": 0.0, "position_max": 350.0},
        "stepper_z": {"position_max": 345.0},
        "gcode_macro product_param": {"variable_bed_size_x": "350", "variable_bed_size_y": 350},
    }}}}));
    assert_eq!(f["build_volume"]["declared_bed_x"], json!(350.0));
    assert_eq!(f["build_volume"]["declared_bed_y"], json!(350.0));
    assert_eq!(HardwareData::from_facts(&f).build_volume.z_max, 345.0);
}

#[test]
fn settings_without_axis_travel_give_no_bed() {
    let f = config_facts(&json!({"status": {"configfile": {"settings": {
        "printer": {"kinematics": "cartesian"},
    }}}}));
    assert!(!f.contains_key("build_volume"));
    assert_eq!(f["klipper_kinematics"], json!("cartesian"));
}

#[test]
fn every_heuristic_type_in_the_shipped_database_is_one_this_build_scores() {
    let unknown: Vec<String> = bundled()
        .printers
        .iter()
        .flat_map(|p| p.heuristics.iter())
        .filter(|h| !knows_heuristic(h))
        .map(|h| h["type"].to_string())
        .collect();
    assert!(unknown.is_empty(), "unknown heuristic types: {unknown:?}");
}

#[test]
fn every_picture_the_shipped_database_names_is_a_plain_file_name() {
    for p in &bundled().printers {
        assert!(is_plain_image_name(&p.image), "{}: {:?}", p.id, p.image);
    }
}

// --- Scoring rules, each on a small database ---

fn db(printers: Value) -> PrinterDb {
    printer_db::parse(
        serde_json::to_string(&json!({"version": "2.0", "printers": printers}))
            .unwrap()
            .as_bytes(),
    )
    .unwrap()
}

fn hw(objects: &[&str]) -> HardwareData {
    let mut h = HardwareData::default();
    h.set_objects(objects.iter().map(|s| s.to_string()).collect());
    h
}

fn h(kind: &str, field: &str, pattern: &str, confidence: i64) -> Value {
    json!({"type": kind, "field": field, "pattern": pattern, "confidence": confidence})
}

fn entry(name: &str, image: &str, heuristics: Vec<Value>) -> Value {
    json!({"id": name, "name": name, "image": image, "heuristics": heuristics})
}

fn winner(d: &PrinterDb, hw: &HardwareData) -> Option<String> {
    detect(d, hw).map(|d| d.name)
}

#[tokio::test]
async fn the_machine_name_a_vendor_firmware_reports_is_matched_over_the_os_host_name() {
    let d = db(json!([entry(
        "QIDI family",
        "q.png",
        vec![h("hostname_match", "hostname", "qidi", 90)]
    )]));
    // The Q2's OS calls itself linaro-alip; its Moonraker reports the machine as QIDI.
    let f = discovered("qidi_q2").await;
    assert_eq!(f["klipper_hostname"], json!("linaro-alip"));
    assert_eq!(
        winner(&d, &HardwareData::from_facts(&f)).as_deref(),
        Some("QIDI family")
    );

    let mut no_machine_name = f.clone();
    no_machine_name.remove("machine_name");
    assert_eq!(
        winner(&d, &HardwareData::from_facts(&no_machine_name)),
        None
    );
}

#[test]
fn a_matching_heuristic_of_confidence_minus_one_rules_the_entry_out() {
    let d = db(json!([
        entry(
            "Strong",
            "s.png",
            vec![
                h("object_exists", "printer_objects", "box", 95),
                h("object_exists", "printer_objects", "tray", -1),
            ]
        ),
        entry(
            "Weaker",
            "w.png",
            vec![h("object_exists", "printer_objects", "box", 80)]
        ),
    ]));
    assert_eq!(winner(&d, &hw(&["box"])).as_deref(), Some("Strong"));
    assert_eq!(winner(&d, &hw(&["box", "tray"])).as_deref(), Some("Weaker"));
}

#[test]
fn an_exclude_rules_the_entry_out_whatever_else_matches() {
    let d = db(json!([
        entry(
            "A",
            "a.png",
            vec![
                h("object_exists", "printer_objects", "quad_gantry_level", 95),
                h("macro_exclude", "macros", "FORGE", 0),
            ]
        ),
        entry(
            "B",
            "b.png",
            vec![h(
                "object_exists",
                "printer_objects",
                "quad_gantry_level",
                60
            )]
        ),
    ]));
    assert_eq!(winner(&d, &hw(&["quad_gantry_level"])), Some("A".into()));
    assert_eq!(
        winner(
            &d,
            &hw(&["quad_gantry_level", "gcode_macro SUPPORT_FORGE_X"])
        ),
        Some("B".into())
    );
}

#[test]
fn a_required_object_counts_only_once_objects_were_reported() {
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![
            h("hostname_match", "hostname", "voron", 80),
            h("object_required", "printer_objects", "quad_gantry_level", 0),
        ]
    )]));
    let mut unreported = HardwareData {
        hostname: "voron".into(),
        ..HardwareData::default()
    };
    assert_eq!(winner(&d, &unreported), Some("A".into()));
    unreported.set_objects(vec!["z_tilt".into()]);
    assert_eq!(winner(&d, &unreported), None);
}

/// One entry named by the `box` object, with `rule` beside it.
fn boxed(rule: Value) -> PrinterDb {
    db(json!([entry(
        "A",
        "a.png",
        vec![h("object_exists", "printer_objects", "box", 80), rule]
    )]))
}

/// A printer with the `box` object and these travel limits.
fn sized(x: (f64, f64), z_max: f64) -> HardwareData {
    let mut printer = hw(&["box"]);
    (printer.build_volume.x_min, printer.build_volume.x_max) = x;
    printer.build_volume.z_max = z_max;
    printer
}

#[test]
fn a_size_window_rules_an_entry_out_on_the_axes_the_printer_reports() {
    let named = |rule: &PrinterDb, printer: HardwareData| winner(rule, &printer).is_some();
    let narrow =
        boxed(json!({"type": "build_volume_required", "min_x": 200, "max_x": 250, "min_z": 300}));
    assert!(named(&narrow, sized((0.0, 240.0), 320.0)));
    assert!(!named(&narrow, sized((0.0, 300.0), 320.0)));
    assert!(!named(&narrow, sized((0.0, 240.0), 250.0)));
    // Endstop overtravel is not bed: -14..245 spans 245. A centre origin keeps both halves.
    assert!(named(&narrow, sized((-14.0, 245.0), 320.0)));
    assert!(!named(&narrow, sized((-150.0, 150.0), 320.0)));
    // An axis nothing reported is unknown, never outside.
    assert!(named(&narrow, sized((0.0, 0.0), 0.0)));

    let not_tall = boxed(json!({"type": "build_volume_exclude", "min_z": 300}));
    assert!(named(&not_tall, sized((0.0, 240.0), 250.0)));
    assert!(!named(&not_tall, sized((0.0, 240.0), 320.0)));
    assert!(named(&not_tall, sized((0.0, 240.0), 0.0)));
}

#[test]
fn a_hostname_that_names_the_model_outranks_its_size_rules() {
    let oversize = |confidence: i64| {
        let d = db(json!([entry(
            "A",
            "a.png",
            vec![
                h("hostname_match", "hostname", "acme", confidence),
                json!({"type": "build_volume_required", "max_x": 250}),
            ]
        )]));
        let mut printer = sized((0.0, 300.0), 0.0);
        printer.hostname = "acme".into();
        winner(&d, &printer).is_some()
    };
    assert!(oversize(90));
    assert!(!oversize(89));
}

/// Whether a `hostname_match` of `pattern` names a printer called `hostname`.
fn names(pattern: &str, hostname: &str) -> bool {
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![h("hostname_match", "hostname", pattern, 80)]
    )]));
    let printer = HardwareData {
        hostname: hostname.into(),
        ..HardwareData::default()
    };
    winner(&d, &printer).is_some()
}

#[test]
fn a_short_hostname_pattern_is_a_whole_word() {
    for hostname in ["sr", "printer-SR", "FlsunSR", "sr2"] {
        assert!(names("sr", hostname), "{hostname}");
    }
    assert!(!names("sr", "printsrv"));
    assert!(names("v0", "v01"));
    assert!(!names("v0", "sv08"));
}

#[test]
fn a_hostname_pattern_never_cuts_a_number_in_two() {
    assert!(!names("plus-5", "K2Plus-50C1"));
    assert!(names("plus-5", "qidi-plus-5"));
    assert!(names("k1", "k1cprinter"));
    assert!(!names("2 pro", "k12 pro"));
    // An exclusion stays a plain substring, so "plus-5" still rules this one out.
    let excluded = db(json!([entry(
        "A",
        "a.png",
        vec![
            h("hostname_match", "hostname", "k2", 80),
            h("hostname_exclude", "hostname", "plus-5", 0),
        ]
    )]));
    let printer = HardwareData {
        hostname: "K2Plus-50C1".into(),
        ..HardwareData::default()
    };
    assert_eq!(winner(&excluded, &printer), None);
}

#[test]
fn an_object_rule_reads_macro_names_only_when_it_asks_for_them() {
    let printer = hw(&["box", "gcode_macro PROBE_AIR"]);
    let named = |kind: &str, pattern: &str| {
        let rule = h(kind, "printer_objects", pattern, 10);
        detect(&boxed(rule), &printer).map(|d| d.confidence)
    };
    assert_eq!(named("object_exists", "probe_air"), Some(80));
    assert_eq!(named("object_exists", "gcode_macro probe_air"), Some(83));
    assert_eq!(named("object_required", "probe_air"), None);
    assert_eq!(named("object_exclude", "probe_air"), Some(80));
    assert_eq!(named("object_exclude", "gcode_macro probe_air"), None);
}

#[test]
fn corroborating_matches_alone_name_nothing() {
    let mut volume = h("build_volume_range", "bed_mesh", "", 50);
    volume["min_x"] = json!(200);
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![
            json!({"type": "mcu_match", "field": "mcu", "pattern": "stm32", "confidence": 40, "corroborating": true}),
            volume,
        ]
    )]));
    let mut hw = hw(&[]);
    hw.mcu = "stm32f407xx".into();
    hw.build_volume.x_max = 300.0;
    hw.build_volume.y_max = 300.0;
    assert_eq!(detect(&d, &hw), None);
}

#[test]
fn an_identifying_bed_needs_its_declared_kinematics() {
    let mut volume = h("build_volume_range", "bed_mesh", "", 70);
    volume["identifying"] = json!(true);
    volume["min_x"] = json!(200);
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![
            volume,
            h("kinematics_match", "kinematics", "corexy", 30),
            h("cpu_arch_match", "cpu_arch", "aarch64", 10),
        ]
    )]));
    let mut hw = hw(&[]);
    hw.build_volume.x_max = 250.0;
    hw.build_volume.y_max = 250.0;
    hw.cpu_arch = "aarch64".into();
    hw.kinematics = "cartesian".into();
    assert_eq!(detect(&d, &hw), None);
    hw.kinematics = "corexy".into();
    assert_eq!(detect(&d, &hw).unwrap().confidence, 76);
}

#[test]
fn extra_identifying_matches_add_three_each_up_to_twelve() {
    let many: Vec<Value> = (0..8)
        .map(|i| h("object_exists", "printer_objects", &format!("thing{i}"), 50))
        .collect();
    let d = db(json!([entry("A", "a.png", many)]));
    let two = hw(&["thing0", "thing1"]);
    assert_eq!(detect(&d, &two).unwrap().confidence, 53);
    let all: Vec<String> = (0..8).map(|i| format!("thing{i}")).collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    assert_eq!(detect(&d, &hw(&all)).unwrap().confidence, 62);
}

#[test]
fn a_tie_between_two_machines_is_ambiguous_and_shows_no_model() {
    let d = db(json!([
        entry(
            "A",
            "a.png",
            vec![h("object_exists", "printer_objects", "chamber", 80)]
        ),
        entry(
            "B",
            "b.png",
            vec![h("object_exists", "printer_objects", "chamber", 80)]
        ),
    ]));
    let found = detect(&d, &hw(&["chamber"])).unwrap();
    assert!(found.ambiguous);
    assert_eq!(found.name, "A");
    let mut f = Facts::new();
    f.insert("klipper_objects".into(), json!(["chamber"]));
    assert_eq!(model(&d, &f), None);
}

#[test]
fn a_tie_between_two_spellings_of_one_machine_is_not_ambiguous() {
    let d = db(json!([
        entry(
            "A stock",
            "a.png",
            vec![h("object_exists", "printer_objects", "chamber", 80)]
        ),
        entry(
            "A modded",
            "a.png",
            vec![h("object_exists", "printer_objects", "chamber", 80)]
        ),
    ]));
    assert!(!detect(&d, &hw(&["chamber"])).unwrap().ambiguous);
}

#[test]
fn a_separator_breaks_a_tie_between_strong_matches() {
    // A corroborating separator: it adds no confidence, only lead over the look-alike.
    let mut sep = h("object_exists", "printer_objects", "air_filter", 20);
    sep["separator"] = json!(true);
    sep["corroborating"] = json!(true);
    let d = db(json!([
        entry(
            "Plain",
            "plain.png",
            vec![h("object_exists", "printer_objects", "chamber", 90)]
        ),
        entry(
            "S",
            "s.png",
            vec![h("object_exists", "printer_objects", "chamber", 90), sep]
        ),
    ]));
    let found = detect(&d, &hw(&["chamber", "air_filter"])).unwrap();
    assert_eq!(found.confidence, 90);
    assert!(!found.ambiguous, "{found:?}");
}

#[test]
fn a_separator_adds_nothing_to_a_weak_match() {
    let mut sep = h("object_exists", "printer_objects", "air_filter", 20);
    sep["separator"] = json!(true);
    sep["corroborating"] = json!(true);
    let d = db(json!([
        entry(
            "Plain",
            "plain.png",
            vec![h("object_exists", "printer_objects", "chamber", 84)]
        ),
        entry(
            "S",
            "s.png",
            vec![h("object_exists", "printer_objects", "chamber", 84), sep]
        ),
    ]));
    assert!(
        detect(&d, &hw(&["chamber", "air_filter"]))
            .unwrap()
            .ambiguous
    );
}

#[test]
fn an_add_on_never_names_the_printer() {
    let d = db(json!([
        {"id": "probe", "name": "Klicky", "image": "k.png", "show_in_list": false,
         "heuristics": [h("object_exists", "printer_objects", "probe", 99)]},
        entry("A", "a.png", vec![h("object_exists", "printer_objects", "probe", 40)]),
    ]));
    assert_eq!(winner(&d, &hw(&["probe"])), Some("A".into()));
}

#[test]
fn below_seventy_shows_no_model() {
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![h("object_exists", "printer_objects", "x", 69)]
    )]));
    let mut f = Facts::new();
    f.insert("klipper_objects".into(), json!(["x"]));
    assert_eq!(model(&d, &f), None);
    let d = db(json!([entry(
        "A",
        "a.png",
        vec![h("object_exists", "printer_objects", "x", 70)]
    )]));
    assert_eq!(model(&d, &f), shown("A", "a.png"));
}

#[test]
fn a_picture_that_is_a_path_or_url_is_not_shown() {
    for bad in [
        "../a.png",
        "https://x/a.png",
        "A.png",
        "a.svg",
        ".png",
        "a b.png",
    ] {
        assert!(!is_plain_image_name(bad), "{bad}");
    }
    assert!(is_plain_image_name("doron_velta.png"));
}

#[test]
fn patterns_match_any_case_and_anchor_at_either_end() {
    let names = ["gcode_macro BOX_UNLOAD", "box"];
    assert!(has_pattern(&names, "Box_Unload"));
    assert!(has_pattern(&names, "^box$"));
    assert!(!has_pattern(&["gcode_macro BOX_UNLOAD"], "^box$"));
    assert!(has_pattern(&["gcode_macro BOX_UNLOAD"], "unload$"));
    assert!(!has_pattern(&["gcode_macro BOX_UNLOAD"], "^unload"));
    assert!(!has_pattern(&names, "^$"));
}

#[test]
fn objects_sort_into_the_buckets_helixscreen_reads() {
    let h = hw(&[
        "extruder",
        "extruder1",
        "extruder_stepper belt",
        "heater_bed",
        "temperature_sensor chamber",
        "temperature_sensor weightValue",
        "temperature_fan exhaust",
        "bme280 enclosure",
        "output_pin caselight",
        "output_pin fan0",
        "output_pin fan0_en",
        "output_pin pump_en",
        "neopixel status",
        "led_effect rainbow",
        "stepper_z1",
        "mcu",
    ]);
    assert_eq!(h.heaters, ["extruder", "extruder1", "heater_bed"]);
    assert_eq!(
        h.sensors,
        [
            "temperature_sensor chamber",
            "temperature_fan exhaust",
            "bme280 enclosure"
        ]
    );
    assert_eq!(
        h.fans,
        ["temperature_fan exhaust", "output_pin fan0"],
        "an enable pin beside its fan is not a second fan"
    );
    assert_eq!(h.leds, ["output_pin caselight", "neopixel status"]);
    assert_eq!(h.steppers, ["stepper_z1"]);
}

#[test]
fn a_lone_fan_enable_pin_stays_a_fan() {
    assert_eq!(hw(&["output_pin fan0_en"]).fans, ["output_pin fan0_en"]);
}

#[test]
fn an_oversized_object_list_is_cut_to_five_thousand_names() {
    let names: Vec<Value> = (0..6000).map(|i| json!(format!("o{i}"))).collect();
    let long = "x".repeat(300);
    let mut f = Facts::new();
    f.insert(
        "klipper_objects".into(),
        Value::Array([vec![json!(long)], names].concat()),
    );
    f.insert("klipper_hostname".into(), json!("h".repeat(254)));
    let hw = HardwareData::from_facts(&f);
    assert_eq!(hw.printer_objects.len(), 5000);
    assert_eq!(hw.printer_objects[0], "o0");
    assert_eq!(hw.hostname, "");
}

#[test]
fn another_major_version_is_refused() {
    let bytes = br#"{"version": "3.0", "printers": []}"#;
    assert!(matches!(
        printer_db::parse(bytes),
        Err(printer_db::DbError::Version(_))
    ));
    assert!(printer_db::parse(br#"{"version": "2.7", "printers": []}"#).is_ok());
}

#[test]
fn the_database_is_published_beside_the_printer_list() {
    assert_eq!(
        printer_db::location_beside("https://releases.example.org/installer/manifest.json"),
        "https://releases.example.org/installer/printer_database.json"
    );
    assert_eq!(
        printer_db::location_beside("/tmp/list/manifest.json"),
        "/tmp/list/printer_database.json"
    );
}

// --- The published copy ---

#[path = "support/printer_list.rs"]
mod printer_list;
use helix_installer_core::manifest_sig::{ListSigError, SignatureError};
use printer_list::{list_keys, sign_db, sign_db_at, SIGNED_AT};

fn at(secs: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

const SMALL_DB: &[u8] =
    br#"{"version": "2.1", "printers": [{"id": "a", "name": "A", "image": "a.png"}]}"#;

#[test]
fn a_published_copy_is_read_only_when_its_signature_verifies() {
    let sig = sign_db(SMALL_DB);
    let db = printer_db::verify_and_parse(SMALL_DB, &sig, &list_keys()).unwrap();
    assert_eq!(db.printers[0].name, "A");
    let tampered = [SMALL_DB, b" "].concat();
    assert_eq!(
        printer_db::verify_and_parse(&tampered, &sig, &list_keys()),
        Err(printer_db::DbError::BadSignature(ListSigError::Signature(
            SignatureError::Ed25519
        )))
    );
}

#[test]
fn the_cached_copy_serves_for_thirty_days_and_only_while_it_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let cache = printer_db::DbCache::new(dir.path().to_path_buf(), &list_keys());
    cache
        .store(SMALL_DB, &sign_db(SMALL_DB), at(1_000_000))
        .unwrap();
    assert!(cache.load(at(1_000_000 + 29 * 86_400)).is_some());
    assert!(cache.load(at(1_000_000 + 30 * 86_400)).is_none());
    // A valid database put in its place without its signature is not read.
    std::fs::write(dir.path().join("printer_database.json"), SMALL_DB_B).unwrap();
    assert!(printer_db::parse(SMALL_DB_B).is_ok());
    assert!(cache.load(at(1_000_001)).is_none());
}

#[test]
fn a_database_signed_before_the_cached_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let cache = printer_db::DbCache::new(dir.path().to_path_buf(), &list_keys());
    let accept = |signed| cache.accept(SMALL_DB, &sign_db_at(SMALL_DB, signed), at(1_000_000));
    assert!(accept(SIGNED_AT).is_ok());
    assert_eq!(
        accept(SIGNED_AT - 1),
        Err(printer_db::DbError::BadSignature(ListSigError::Older))
    );
    assert!(accept(SIGNED_AT + 1).is_ok());
}

const SMALL_DB_B: &[u8] =
    br#"{"version": "2.1", "printers": [{"id": "a", "name": "B", "image": "a.png"}]}"#;

#[test]
fn a_signed_copy_that_scores_by_an_unknown_heuristic_type_is_refused() {
    let newer = br#"{"version": "2.0", "printers": [{"id": "a", "name": "A", "image": "a.png",
        "heuristics": [{"type": "board_exclude", "field": "mcu", "pattern": "x"}]}]}"#;
    assert_eq!(
        printer_db::verify_and_parse(newer, &sign_db(newer), &list_keys()),
        Err(printer_db::DbError::UnknownHeuristic(
            "board_exclude".into()
        ))
    );
    let known = br#"{"version": "2.0", "printers": [{"id": "a", "name": "A", "image": "a.png",
        "heuristics": [{"type": "hostname_exclude", "field": "hostname", "pattern": "x"}]}]}"#;
    assert!(printer_db::verify_and_parse(known, &sign_db(known), &list_keys()).is_ok());
}

#[test]
fn versions_order_by_each_number() {
    use printer_db::compare_versions;
    use std::cmp::Ordering::*;
    assert_eq!(compare_versions("2.10", "2.9"), Greater);
    assert_eq!(compare_versions("2.0", "2"), Equal);
    assert_eq!(compare_versions("2.0", "2.0.1"), Less);
    assert_eq!(compare_versions("2.1", "2.0"), Greater);
}

#[test]
fn offline_the_cache_serves_unless_the_built_in_copy_is_newer() {
    let a = printer_db::parse(SMALL_DB).unwrap();
    let b = printer_db::parse(SMALL_DB_B).unwrap();
    let pick = |cached: &PrinterDb, built_in: &PrinterDb| {
        let (db, from) = printer_db::unless_older(Some((cached.clone(), "cached")), built_in);
        (db.printers[0].name.clone(), from)
    };
    // SMALL_DB is 2.1, SMALL_DB_B 2.1: a tie keeps the copy fetched last.
    let older = printer_db::PrinterDb {
        version: "2.0".into(),
        ..a.clone()
    };
    assert_eq!(pick(&b, &a), ("B".to_string(), "cached"));
    assert_eq!(pick(&older, &b), ("B".to_string(), "built-in"));
    assert_eq!(pick(&b, &older), ("B".to_string(), "cached"));
    assert_eq!(printer_db::unless_older(None, &a).1, "built-in");
}

#[test]
fn offline_a_stale_cache_loses_to_a_newer_synced_built_in_copy() {
    let synced = |stamp: &str, name: &str| {
        let mut db = printer_db::parse(SMALL_DB_B).unwrap();
        db.version = format!("2.0.{stamp}");
        db.printers[0].name = name.into();
        db
    };
    let older = synced("20261201120000", "cached");
    let newer = synced("20261216185411", "built in");
    let pick = |cached: &PrinterDb, built_in: &PrinterDb| {
        printer_db::unless_older(Some((cached.clone(), "cached")), built_in)
            .0
            .printers[0]
            .name
            .clone()
    };
    assert_eq!(pick(&older, &newer), "built in");
    assert_eq!(pick(&synced("20261216185412", "cached"), &newer), "cached");
}

#[test]
fn the_built_in_copy_carries_a_sync_stamp() {
    let parts: Vec<&str> = bundled().version.split('.').collect();
    assert_eq!(parts.len(), 3, "{}", bundled().version);
    assert_eq!(parts[2].len(), 14, "{}", bundled().version);
}
