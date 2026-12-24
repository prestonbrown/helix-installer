// SPDX-License-Identifier: GPL-3.0-or-later

//! Names the printer model the way HelixScreen does: HelixScreen's printer database scored
//! against what Moonraker reports. A port of HelixScreen's `PrinterDetector::detect`
//! (`src/printer/printer_detector.cpp`) and of the object classification it reads
//! (`src/printer/hardware_object_table.cpp`, `PrinterDiscovery::rebuild_buckets`).
//!
//! It only names the model and its picture for the printer list. What the installer can do with
//! a printer is still decided by the manifest's recipes (`identify`).

use crate::facts::Facts;
use crate::printer_db::{as_number, bool_field, int_field, str_field, DbPrinter, PrinterDb};
use serde_json::Value;
use std::cmp::Reverse;

/// Below this confidence the printer list shows no model, as HelixScreen calls under 70 low.
pub const SHOW_MIN_CONFIDENCE: i64 = 70;
/// A separator only adds when the identifying match is at least this strong
/// (HelixScreen's `kAutosaveMinConfidence`).
const SEPARATOR_MIN_CONFIDENCE: i64 = 85;
/// The lead a winner needs over a different machine not to be ambiguous (`kDetectMinMargin`).
const DETECT_MIN_MARGIN: i64 = 1;
const BONUS_PER_EXTRA_MATCH: i64 = 3;
const MAX_BONUS: i64 = 12;
/// A `hostname_match` this strong names the model, not only its vendor or family
/// (`kModelHostnameConfidence`).
const MODEL_HOSTNAME_CONFIDENCE: i64 = 90;
/// Hostname patterns this short or shorter must be whole words: "sr", "u1" and "sw" sit inside
/// ordinary words (`kWholeWordMaxPatternLength`).
const WHOLE_WORD_MAX_PATTERN_LENGTH: usize = 2;

/// The most object names read from a printer, and the longest name kept. A real printer has a
/// few hundred names of a few dozen characters.
const MAX_OBJECTS: usize = 5_000;
const MAX_NAME_LEN: usize = 256;
/// The longest DNS host name.
const MAX_HOSTNAME_LEN: usize = 253;

/// The volume a printer reports: axis travel from its stepper sections, and the bed size a
/// firmware's own config declares where it declares one (0 when it does not).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BuildVolume {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
    /// The height travel, `stepper_z`'s `position_max` (0 when not reported).
    pub z_max: f64,
    pub declared_bed_x: f64,
    pub declared_bed_y: f64,
}

/// What detection reads about one printer (HelixScreen's `PrinterHardwareData`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HardwareData {
    pub heaters: Vec<String>,
    pub sensors: Vec<String>,
    pub fans: Vec<String>,
    pub leds: Vec<String>,
    pub hostname: String,
    pub printer_objects: Vec<String>,
    pub steppers: Vec<String>,
    pub kinematics: String,
    pub mcu: String,
    pub build_volume: BuildVolume,
    pub cpu_arch: String,
    pub os_codename: String,
    /// An object list was read, so an empty bucket means "none" rather than "not reported".
    pub objects_reported: bool,
}

fn fact_str(f: &Facts, key: &str) -> String {
    f.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

impl HardwareData {
    /// From the facts discovery gathered (`discovery::probe_host`), within the size limits above.
    pub fn from_facts(f: &Facts) -> HardwareData {
        let mut hw = HardwareData {
            // HelixScreen detects by the machine name a vendor fork reports, over the OS's.
            hostname: Some(fact_str(f, "machine_name"))
                .filter(|n| !n.is_empty())
                .or_else(|| Some(fact_str(f, "klipper_hostname")))
                .filter(|h| h.len() <= MAX_HOSTNAME_LEN)
                .unwrap_or_default(),
            kinematics: fact_str(f, "klipper_kinematics"),
            mcu: fact_str(f, "mcu_chip"),
            cpu_arch: fact_str(f, "cpu_arch"),
            os_codename: fact_str(f, "os_codename"),
            build_volume: f
                .get("build_volume")
                .map(|v| {
                    let at = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                    BuildVolume {
                        x_min: at("x_min"),
                        x_max: at("x_max"),
                        y_min: at("y_min"),
                        y_max: at("y_max"),
                        z_max: at("z_max"),
                        declared_bed_x: at("declared_bed_x"),
                        declared_bed_y: at("declared_bed_y"),
                    }
                })
                .unwrap_or_default(),
            ..HardwareData::default()
        };
        if let Some(objects) = f.get("klipper_objects").and_then(Value::as_array) {
            let names = objects
                .iter()
                .filter_map(Value::as_str)
                .filter(|n| n.len() <= MAX_NAME_LEN)
                .take(MAX_OBJECTS)
                .map(str::to_string);
            hw.set_objects(names.collect());
        }
        hw
    }

    /// Takes Klipper's object list and sorts it into the buckets detection reads.
    pub fn set_objects(&mut self, objects: Vec<String>) {
        self.objects_reported = true;
        for name in objects.iter().filter(|n| !n.is_empty()) {
            let bucket = match classify(name) {
                Kind::Heater => Some(&mut self.heaters),
                Kind::Sensor => Some(&mut self.sensors),
                Kind::Fan => Some(&mut self.fans),
                Kind::Led => Some(&mut self.leds),
                Kind::Stepper => Some(&mut self.steppers),
                Kind::TemperatureFan => {
                    self.sensors.push(name.clone());
                    Some(&mut self.fans)
                }
                Kind::Other => None,
            };
            if let Some(b) = bucket {
                b.push(name.clone());
            }
        }
        remove_fan_enable_pins(&mut self.fans);
        self.printer_objects = objects;
    }
}

/// The buckets HelixScreen's `rebuild_buckets` fills; a `temperature_fan` is both a fan and a
/// sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Heater,
    Sensor,
    Fan,
    TemperatureFan,
    Led,
    Stepper,
    /// Classified as something no bucket holds (a probe, an MCU, a filament sensor), or nothing.
    Other,
}

#[derive(Clone, Copy)]
enum Match {
    Exact,
    ExactNoCase,
    Prefix,
    BareOrPrefix,
}

/// HelixScreen's object-list rows (`kRows`, the ones an object list can match), scanned in order;
/// the first that matches decides. Rows for kinds no bucket holds stay, so they keep claiming
/// their names ahead of later rows.
const ROWS: &[(Match, &str, Kind)] = &[
    (Match::Prefix, "stepper_", Kind::Stepper),
    (Match::Exact, "heater_bed", Kind::Heater),
    (Match::Prefix, "heater_generic ", Kind::Heater),
    (
        Match::ExactNoCase,
        "temperature_sensor cutvalue",
        Kind::Other,
    ),
    (
        Match::ExactNoCase,
        "temperature_sensor weightvalue",
        Kind::Other,
    ),
    (
        Match::ExactNoCase,
        "temperature_sensor filamentvalue",
        Kind::Other,
    ),
    (Match::Prefix, "temperature_sensor ", Kind::Sensor),
    (Match::Prefix, "temperature_fan ", Kind::TemperatureFan),
    (Match::Prefix, "tmc2240 ", Kind::Sensor),
    (Match::Prefix, "tmc2130 ", Kind::Other),
    (Match::Prefix, "tmc2208 ", Kind::Other),
    (Match::Prefix, "tmc2209 ", Kind::Other),
    (Match::Prefix, "tmc2660 ", Kind::Other),
    (Match::Prefix, "tmc5160 ", Kind::Other),
    (Match::BareOrPrefix, "mcu", Kind::Other),
    (Match::Exact, "fan_feedback", Kind::Other),
    (Match::Exact, "fan", Kind::Fan),
    (Match::Prefix, "heater_fan ", Kind::Fan),
    (Match::Prefix, "heater_fan_throttled ", Kind::Fan),
    (Match::Prefix, "controller_fan ", Kind::Fan),
    (Match::ExactNoCase, "fan_generic pcb_fan", Kind::Fan),
    (Match::Prefix, "fan_generic ", Kind::Fan),
    (Match::Prefix, "led_effect ", Kind::Other),
    (Match::BareOrPrefix, "neopixel", Kind::Led),
    (Match::BareOrPrefix, "dotstar", Kind::Led),
    (Match::Prefix, "led ", Kind::Led),
];

/// Humidity-capable sensor chips, which count as sensors (`humidity_sensor_chips`).
const HUMIDITY_CHIP_PREFIXES: &[&str] = &[
    "bme280 ",
    "htu21d ",
    "sht3x ",
    "aht10 ",
    "aht20 ",
    "aht20_f ",
    "aht3x ",
    "temperature_oams ",
];

/// `extruder`, or `extruder` followed by one to three digits (`is_extruder_name`).
fn is_extruder_name(name: &str) -> bool {
    name.strip_prefix("extruder").is_some_and(|digits| {
        digits.is_empty() || (digits.len() <= 3 && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn row_matches(m: Match, pattern: &str, name: &str) -> bool {
    match m {
        Match::Exact => name == pattern,
        Match::ExactNoCase => name.eq_ignore_ascii_case(pattern),
        Match::Prefix => name.starts_with(pattern),
        Match::BareOrPrefix => {
            name == pattern
                || name
                    .strip_prefix(pattern)
                    .is_some_and(|rest| rest.starts_with(' '))
        }
    }
}

fn contains_no_case(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

/// An `output_pin` is a fan, else a light, by the words in its name (`output_pin_kind`).
fn output_pin_kind(pin: &str) -> Kind {
    if contains_no_case(pin, "fan") {
        Kind::Fan
    } else if ["light", "led", "lamp"]
        .iter()
        .any(|w| contains_no_case(pin, w))
    {
        Kind::Led
    } else {
        Kind::Other
    }
}

fn classify(name: &str) -> Kind {
    if is_extruder_name(name) {
        return Kind::Heater;
    }
    if let Some(pin) = name.strip_prefix("output_pin ") {
        return output_pin_kind(pin);
    }
    if HUMIDITY_CHIP_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return Kind::Sensor;
    }
    ROWS.iter()
        .find(|(m, pattern, _)| row_matches(*m, pattern, name))
        .map_or(Kind::Other, |(_, _, kind)| *kind)
}

/// Drops a fan-named `output_pin` that only gates a sibling pin (`fan0_en` beside `fan0`); a
/// lone enable pin stays, since it may be the only control that fan has.
fn remove_fan_enable_pins(fans: &mut Vec<String>) {
    const PREFIX: &str = "output_pin ";
    let names = fans.clone();
    let has_sibling = |stem: &str| {
        names.iter().any(|f| {
            f.strip_prefix(PREFIX)
                .is_some_and(|p| p.eq_ignore_ascii_case(stem))
        })
    };
    fans.retain(|fan| {
        let Some(pin) = fan.strip_prefix(PREFIX) else {
            return true;
        };
        !["_en", "_enable"].iter().any(|suffix| {
            pin.len() >= suffix.len()
                && pin.is_char_boundary(pin.len() - suffix.len())
                && pin[pin.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
                && has_sibling(&pin[..pin.len() - suffix.len()])
        })
    });
}

/// Case-insensitive substring search over `names`. A leading `^` pins the pattern to the start
/// of a name and a trailing `$` to its end; a bare anchor names nothing (`helix::has_pattern`).
pub fn has_pattern<S: AsRef<str>>(names: &[S], pattern: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let at_start = p.starts_with('^');
    let at_end = p.len() > usize::from(at_start) && p.ends_with('$');
    let core = &p[usize::from(at_start)..p.len() - usize::from(at_end)];
    if core.is_empty() {
        return false;
    }
    names.iter().any(|n| {
        let n = n.as_ref().to_ascii_lowercase();
        match (at_start, at_end) {
            (true, true) => n == core,
            (true, false) => n.starts_with(core),
            (false, true) => n.ends_with(core),
            (false, false) => n.contains(core),
        }
    })
}

/// Whether a word ends and another begins between `text[pos - 1]` and `text[pos]`; either side
/// may be off the string. Word edges are punctuation, a letter next to a digit, and a lowercase
/// letter before an uppercase one, so "K2Plus-50C1" and "FlsunSR" split where a person would.
fn is_word_edge(text: &[u8], pos: usize) -> bool {
    if pos == 0 || pos >= text.len() {
        return true;
    }
    let (before, after) = (text[pos - 1], text[pos]);
    !before.is_ascii_alphanumeric()
        || !after.is_ascii_alphanumeric()
        || before.is_ascii_digit() != after.is_ascii_digit()
        || (before.is_ascii_lowercase() && after.is_ascii_uppercase())
}

/// Whether `text[pos - 1]` and `text[pos]` are two digits of one number.
fn splits_number(text: &[u8], pos: usize) -> bool {
    pos > 0 && pos < text.len() && text[pos - 1].is_ascii_digit() && text[pos].is_ascii_digit()
}

/// `has_pattern` for a hostname. A pattern longer than `WHOLE_WORD_MAX_PATTERN_LENGTH` never
/// cuts a number in two ("plus-5" is not in "K2Plus-50C1"). A shorter one has to be a whole word
/// of the hostname, though a number may continue after its last digit ("v0" names "v01", not
/// "sv08"). An anchored pattern matches as `has_pattern` does.
fn has_hostname_pattern(hostnames: &[String], pattern: &str) -> bool {
    if pattern.starts_with('^') || pattern.ends_with('$') {
        return has_pattern(hostnames, pattern);
    }
    let wanted = pattern.to_ascii_lowercase().into_bytes();
    let Some(&last) = wanted.last() else {
        return false;
    };
    let whole_word = wanted.len() <= WHOLE_WORD_MAX_PATTERN_LENGTH;
    hostnames.iter().any(|hostname| {
        let text = hostname.as_bytes();
        text.to_ascii_lowercase()
            .windows(wanted.len())
            .enumerate()
            .filter(|(_, w)| *w == wanted)
            .any(|(at, _)| {
                let end = at + wanted.len();
                if whole_word {
                    is_word_edge(text, at)
                        && (is_word_edge(text, end)
                            || (last.is_ascii_digit() && splits_number(text, end)))
                } else {
                    !splits_number(text, at) && !splits_number(text, end)
                }
            })
    })
}

/// `has_pattern`, with the whole-word rule for the hostname field.
fn field_has_pattern(field: &str, values: &[String], pattern: &str) -> bool {
    if field == "hostname" {
        has_hostname_pattern(values, pattern)
    } else {
        has_pattern(values, pattern)
    }
}

/// The Klipper objects an `object_*` rule reads. A macro is a name somebody chose, not
/// hardware, so it is left out unless the pattern asks for macros.
fn objects_for_pattern(hw: &HardwareData, pattern: &str) -> Vec<String> {
    let macros_asked = contains_no_case(pattern, "gcode_macro");
    hw.printer_objects
        .iter()
        .filter(|o| macros_asked || !o.starts_with("gcode_macro "))
        .cloned()
        .collect()
}

fn field_data(hw: &HardwareData, field: &str) -> Vec<String> {
    match field {
        "sensors" => hw.sensors.clone(),
        "fans" => hw.fans.clone(),
        "heaters" => hw.heaters.clone(),
        "leds" => hw.leds.clone(),
        "printer_objects" => hw.printer_objects.clone(),
        "steppers" => hw.steppers.clone(),
        "hostname" => vec![hw.hostname.clone()],
        "kinematics" => vec![hw.kinematics.clone()],
        "mcu" => vec![hw.mcu.clone()],
        "cpu_arch" => vec![hw.cpu_arch.clone()],
        "os_codename" => vec![hw.os_codename.clone()],
        _ => Vec::new(),
    }
}

fn is_corroborating_only(h: &Value) -> bool {
    bool_field(h, "corroborating", false)
        || (str_field(h, "type") == "build_volume_range" && !bool_field(h, "identifying", false))
}

fn check_build_volume_range(v: &BuildVolume, h: &Value) -> bool {
    let (x, y) = match str_field(h, "measure") {
        "" => (v.x_max - v.x_min, v.y_max - v.y_min),
        "declared_bed" => (v.declared_bed_x, v.declared_bed_y),
        _ => return false,
    };
    if x <= 0.0 || y <= 0.0 {
        return false;
    }
    // A bound that is present but not a number reads as 0, as HelixScreen's safe_float does.
    let bound = |k: &str| h.get(k).map(|b| as_number(b).unwrap_or(0.0));
    let below = |size: f64, k: &str| bound(k).is_some_and(|b| size < b);
    let above = |size: f64, k: &str| bound(k).is_some_and(|b| size > b);
    !(below(x, "min_x") || above(x, "max_x") || below(y, "min_y") || above(y, "max_y"))
}

/// The printable span of one travel range (`printable_axis_span`). A negative minimum that is
/// small next to the maximum is endstop overtravel, so the span starts at 0; a centre-origin
/// range keeps its full extent.
fn printable_axis_span(min: f64, max: f64) -> f32 {
    let (min, max) = (min as f32, max as f32);
    if min < 0.0 && -min * 2.0 < max {
        max
    } else {
        max - min
    }
}

/// Where a printer's size stands against a `build_volume_required` or `build_volume_exclude`
/// window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeFit {
    Inside,
    Outside,
    Unknown,
}

/// Each axis the window names is judged alone: X and Y by the printable span, Z by the height
/// travel. An axis the configfile did not report is unknown, never outside.
fn fit_build_volume(v: &BuildVolume, h: &Value) -> SizeFit {
    let axes = [
        ("min_x", "max_x", printable_axis_span(v.x_min, v.x_max)),
        ("min_y", "max_y", printable_axis_span(v.y_min, v.y_max)),
        ("min_z", "max_z", v.z_max as f32),
    ];
    let mut fit = SizeFit::Inside;
    for (min_key, max_key, size) in axes {
        let bound = |k: &str| h.get(k).and_then(as_number).unwrap_or(0.0) as f32;
        let (low, high) = (bound(min_key), bound(max_key));
        if low <= 0.0 && high <= 0.0 {
            continue;
        }
        if size <= 0.0 {
            fit = SizeFit::Unknown;
        } else if (low > 0.0 && size < low) || (high > 0.0 && size > high) {
            return SizeFit::Outside;
        }
    }
    fit
}

/// A heuristic's outcome for one printer entry.
enum Outcome {
    Exclude,
    Score(i64),
    Unknown,
}

/// The confidence that means "not this printer" (HelixScreen's `kHeuristicExclude`).
const HEURISTIC_EXCLUDE: i64 = -1;

fn execute_known(h: &Value, hw: &HardwareData) -> Outcome {
    let kind = str_field(h, "type");
    let field = str_field(h, "field");
    let pattern = str_field(h, "pattern");
    let confidence = int_field(h, "confidence");
    let hit = |matched: bool| Outcome::Score(if matched { confidence } else { 0 });
    let exclude_if = |matched: bool| {
        if matched {
            Outcome::Exclude
        } else {
            Outcome::Score(0)
        }
    };
    let contains = |value: &str| !value.is_empty() && contains_no_case(value, pattern);
    match kind {
        "sensor_match" | "fan_match" | "hostname_match" | "led_match" => {
            hit(field_has_pattern(field, &field_data(hw, field), pattern))
        }
        "led_required" | "sensor_required" | "fan_required" | "object_required" => {
            if !hw.objects_reported {
                return Outcome::Score(0);
            }
            let data = if kind == "object_required" {
                objects_for_pattern(hw, pattern)
            } else {
                field_data(hw, field)
            };
            exclude_if(!has_pattern(&data, pattern))
        }
        "object_exclude" => exclude_if(has_pattern(&objects_for_pattern(hw, pattern), pattern)),
        // A hostname exclusion stays a plain substring: it names a sibling ("k1c" rules the K1
        // out of "k1cprinter").
        "led_exclude"
        | "sensor_exclude"
        | "fan_exclude"
        | "os_codename_exclude"
        | "hostname_exclude" => exclude_if(has_pattern(&field_data(hw, field), pattern)),
        "fan_combo" => {
            let data = field_data(hw, field);
            let all = h
                .get("patterns")
                .and_then(Value::as_array)
                .is_some_and(|ps| {
                    ps.iter()
                        .filter_map(Value::as_str)
                        .all(|p| has_pattern(&data, p))
                });
            hit(all)
        }
        "kinematics_match" => hit(contains(&hw.kinematics)),
        "kinematics_exclude" => exclude_if(contains(&hw.kinematics)),
        "object_exists" => hit(has_pattern(&objects_for_pattern(hw, pattern), pattern)),
        "stepper_count" => {
            if pattern == "stepper_a" {
                return hit(has_pattern(&hw.steppers, "stepper_a"));
            }
            let want = match pattern {
                "z_count_1" => 1,
                "z_count_2" => 2,
                "z_count_3" => 3,
                "z_count_4" => 4,
                _ => return Outcome::Score(0),
            };
            let z = hw
                .steppers
                .iter()
                .filter(|s| s.to_ascii_lowercase().starts_with("stepper_z"))
                .count();
            hit(z == want)
        }
        "build_volume_range" => hit(check_build_volume_range(&hw.build_volume, h)),
        "build_volume_required" => {
            exclude_if(fit_build_volume(&hw.build_volume, h) == SizeFit::Outside)
        }
        "build_volume_exclude" => {
            exclude_if(fit_build_volume(&hw.build_volume, h) == SizeFit::Inside)
        }
        "mcu_match" => hit(contains(&hw.mcu)),
        "tool_count" => {
            let Some(count) = pattern.strip_prefix("tool_count_") else {
                return Outcome::Score(0);
            };
            let digits: String = count.chars().take_while(char::is_ascii_digit).collect();
            let Ok(want) = digits.parse::<usize>() else {
                return Outcome::Score(0);
            };
            hit(hw.heaters.iter().filter(|n| is_extruder_name(n)).count() == want)
        }
        "cpu_arch_match" => hit(contains(&hw.cpu_arch)),
        "board_match" => hit(hw.printer_objects.iter().any(|o| {
            (o.starts_with("temperature_sensor ") || o.starts_with("temperature_host "))
                && o.split_once(' ')
                    .is_some_and(|(_, sensor)| contains_no_case(sensor, pattern))
        })),
        "macro_match" | "macro_exclude" => {
            let found = hw.printer_objects.iter().any(|o| {
                o.strip_prefix("gcode_macro ")
                    .is_some_and(|m| contains_no_case(m, pattern))
            });
            if kind == "macro_exclude" {
                exclude_if(found)
            } else {
                hit(found)
            }
        }
        _ => Outcome::Unknown,
    }
}

/// Whether this build scores heuristics of `h`'s type; an unknown type scores nothing, as in
/// HelixScreen.
pub fn knows_heuristic(h: &Value) -> bool {
    !matches!(execute_known(h, &HardwareData::default()), Outcome::Unknown)
}

/// One database entry's score against a printer.
#[derive(Debug, Clone, PartialEq)]
struct Score {
    confidence: i64,
    best_single: i64,
    match_count: usize,
    /// Before the 100 ceiling, with any separator's weight.
    uncapped: i64,
}

struct Match1 {
    confidence: i64,
    corroborating: bool,
    volume_based: bool,
    separator: bool,
}

/// Whether the hostname names the model `heuristics` describe.
fn hostname_names_model(heuristics: &[Value], hw: &HardwareData) -> bool {
    heuristics.iter().any(|h| {
        str_field(h, "type") == "hostname_match"
            && int_field(h, "confidence") >= MODEL_HOSTNAME_CONFIDENCE
            && matches!(execute_known(h, hw), Outcome::Score(c) if c > 0)
    })
}

fn is_size_exclusion(h: &Value) -> bool {
    matches!(
        str_field(h, "type"),
        "build_volume_required" | "build_volume_exclude"
    )
}

fn score_printer(p: &DbPrinter, hw: &HardwareData) -> Option<Score> {
    if p.heuristics.is_empty() {
        return None;
    }
    let mut matches: Vec<Match1> = Vec::new();
    let mut declares_kinematics = false;
    let mut kinematics_matched = false;
    // An owner can change a travel limit, so size never overrides such a hostname.
    let model_named = hostname_names_model(&p.heuristics, hw);
    for h in &p.heuristics {
        if model_named && is_size_exclusion(h) {
            continue;
        }
        let is_kinematics = str_field(h, "type") == "kinematics_match";
        declares_kinematics |= is_kinematics;
        match execute_known(h, hw) {
            // A matching heuristic whose confidence is -1 excludes, as HelixScreen's own
            // exclusions do: the two share one value there.
            Outcome::Exclude | Outcome::Score(HEURISTIC_EXCLUDE) => return None,
            Outcome::Score(c) if c > 0 => {
                kinematics_matched |= is_kinematics;
                matches.push(Match1 {
                    confidence: c,
                    corroborating: is_corroborating_only(h),
                    volume_based: str_field(h, "type") == "build_volume_range",
                    separator: bool_field(h, "separator", false),
                });
            }
            Outcome::Score(_) | Outcome::Unknown => {}
        }
    }
    // Strongest first; equal confidences keep the database's order.
    matches.sort_by_key(|m| Reverse(m.confidence));
    let identifying = matches.iter().find(|m| !m.corroborating)?;
    if identifying.volume_based
        && (matches.len() < 2 || (declares_kinematics && !kinematics_matched))
    {
        return None;
    }
    let base = identifying.confidence;
    let identifying_matches = matches.iter().filter(|m| !m.corroborating).count() as i64;
    let bonus = ((identifying_matches - 1) * BONUS_PER_EXTRA_MATCH).min(MAX_BONUS);
    let separation = if !identifying.volume_based && base >= SEPARATOR_MIN_CONFIDENCE {
        matches
            .iter()
            .find(|m| m.separator)
            .map_or(0, |m| m.confidence)
    } else {
        0
    };
    Some(Score {
        confidence: (base + bonus).min(100),
        best_single: base,
        match_count: matches.len(),
        uncapped: base + bonus + separation,
    })
}

/// The model detection settled on.
#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    pub name: String,
    /// The entry's picture file name; empty when it has none.
    pub image: String,
    pub confidence: i64,
    /// A candidate picturing another machine scored within `DETECT_MIN_MARGIN`.
    pub ambiguous: bool,
    /// That nearest candidate picturing another machine, when one scored.
    pub runner_up: Option<String>,
}

/// The best-scoring database entry for `hw`, as HelixScreen's `PrinterDetector::detect` picks
/// it; `None` when no entry scores.
pub fn detect(db: &PrinterDb, hw: &HardwareData) -> Option<Detection> {
    let mut candidates: Vec<(Score, &DbPrinter)> = db
        .printers
        .iter()
        .filter(|p| p.show_in_list)
        .filter_map(|p| score_printer(p, hw).map(|s| (s, p)))
        .filter(|(s, _)| s.confidence > 0)
        .collect();
    // Stable: what every tiebreaker leaves equal stays in database order.
    candidates.sort_by_key(|(s, _)| Reverse((s.confidence, s.best_single, s.match_count)));
    let (winner, entry) = candidates.first()?;
    // Entries picturing the same machine are one answer, so the rival is the best candidate
    // picturing another one.
    let rival = candidates[1..].iter().find(|(_, p)| p.image != entry.image);
    let lead = winner.uncapped - rival.map_or(0, |(s, _)| s.uncapped);
    Some(Detection {
        name: entry.name.clone(),
        image: entry.image.clone(),
        confidence: winner.confidence,
        ambiguous: lead < DETECT_MIN_MARGIN,
        runner_up: rival.map(|(_, p)| p.name.clone()),
    })
}

/// A model for the printer list: its name, and its picture's file name when the database gives
/// a plain `.png` one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub name: String,
    pub image: Option<String>,
}

/// Whether `name` is a picture file name the published `printers/` folder can hold: never a
/// path or a URL.
pub fn is_plain_image_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else {
        return false;
    };
    stem.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// The model to show for a printer found on the network: detected with at least
/// `SHOW_MIN_CONFIDENCE`, and not ambiguous.
pub fn model(db: &PrinterDb, facts: &Facts) -> Option<Model> {
    let hw = HardwareData::from_facts(facts);
    let d = detect(db, &hw)?;
    if d.ambiguous || d.confidence < SHOW_MIN_CONFIDENCE {
        return None;
    }
    Some(Model {
        name: d.name,
        image: Some(d.image).filter(|i| is_plain_image_name(i)),
    })
}
