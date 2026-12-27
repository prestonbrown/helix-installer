// SPDX-License-Identifier: GPL-3.0-or-later

//! Finds printers on the LAN and turns what they say into facts. Identification itself
//! lives in `identify`; nothing here decides what a printer is.

pub mod flashforge;
pub mod mdns;
pub mod progress;
pub mod sweep;
pub mod target;
pub mod usb;

use crate::facts::Facts;
use crate::manifest::MoonrakerProbe;
use crate::steps::probe::{
    moonraker_facts, release_info_facts, zmod_helix, RELEASE_INFO_DIRS, RELEASE_INFO_FILE,
    ZMOD_HELIX_FACT, ZMOD_VARIABLES_DIR, ZMOD_VARIABLES_FILE,
};
use crate::transport::{Env, Host, Moonraker, Result, TransportError};
use serde_json::Value;
use std::net::IpAddr;
use std::time::Duration;

pub use flashforge::parse_flashforge_reply;
pub use progress::{SearchProgress, SearchStage, SearchView};

/// A printer found on the network. `key` is its serial, else its MAC, else its address.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub host: Host,
    pub facts: Facts,
    pub key: String,
}

fn key_of(host: &Host, facts: &Facts) -> String {
    ["serial", "mac"]
        .iter()
        .find_map(|k| facts.get(*k).and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| endpoint(host))
}

/// The address, with the port when it is not Moonraker's usual one.
fn endpoint(host: &Host) -> String {
    if host.moonraker_port == sweep::MOONRAKER_PORT {
        host.addr.clone()
    } else {
        format!("{}:{}", host.addr, host.moonraker_port)
    }
}

fn runs_moonraker(c: &Candidate) -> bool {
    c.facts.contains_key("has_moonraker")
}

fn endpoint_pair(h: &Host) -> (&str, u16) {
    (h.addr.as_str(), h.moonraker_port)
}

impl Candidate {
    pub fn new(host: Host, facts: Facts) -> Self {
        let key = key_of(&host, &facts);
        Candidate { host, facts, key }
    }

    /// Two Moonraker instances are one printer only at the same address and port; a reply
    /// that never reached Moonraker (FlashForge UDP) joins by shared serial or address.
    fn is_same_printer(&self, other: &Candidate) -> bool {
        if runs_moonraker(self) && runs_moonraker(other) {
            return endpoint_pair(&self.host) == endpoint_pair(&other.host);
        }
        self.key == other.key || self.host.addr == other.host.addr
    }

    fn absorb(&mut self, other: Candidate) {
        let take_host = match (runs_moonraker(self), runs_moonraker(&other)) {
            (false, true) => true,
            (true, false) => false,
            _ => endpoint_pair(&other.host) < endpoint_pair(&self.host),
        };
        if take_host {
            self.host = other.host;
        }
        for (k, v) in other.facts {
            self.facts.entry(k).or_insert(v);
        }
        self.key = key_of(&self.host, &self.facts);
    }
}

/// Folds candidates that are the same printer (see `is_same_printer`). The surviving host
/// is the one running Moonraker, ties broken by the lowest (address, port).
pub fn merge(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    for c in candidates {
        match out.iter().position(|o| o.is_same_printer(&c)) {
            Some(i) => out[i].absorb(c),
            None => out.push(c),
        }
        // A fold can make two earlier entries the same printer (a serial learned late).
        let mut i = 0;
        while i < out.len() {
            match (i + 1..out.len()).find(|&j| out[i].is_same_printer(&out[j])) {
                Some(j) => {
                    let other = out.remove(j);
                    out[i].absorb(other);
                }
                None => i += 1,
            }
        }
    }
    out
}

/// A host the user typed by IP.
pub fn manual_host(ip: &str) -> Result<Host> {
    let ip = ip.trim();
    ip.parse::<IpAddr>()
        .map(|a| Host::new(a.to_string()))
        .map_err(|_| TransportError::Protocol(format!("not an IP address: {ip:?}")))
}

/// What Moonraker at the typed `host` says, asked on 7125 and then on the web port; the host
/// comes back with the port that answered, or unchanged when neither did.
pub async fn probe_typed_host(mr: &dyn Moonraker, mut host: Host) -> (Host, Option<Facts>) {
    if let Some(f) = probe_host(mr, &host).await {
        return (host, Some(f));
    }
    let usual = host.moonraker_port;
    host.moonraker_port = sweep::WEB_PORT;
    match probe_host(mr, &host).await {
        Some(f) => (host, Some(f)),
        None => {
            host.moonraker_port = usual;
            (host, None)
        }
    }
}

/// The printers answering on Moonraker's port in the one network the user typed.
pub async fn sweep_network(
    env: &Env,
    net: sweep::Iface,
    window: Duration,
    progress: &SearchProgress,
) -> Vec<Candidate> {
    let hosts = sweep::sweep(env.net.as_ref(), &[net], window, progress).await;
    probe_hosts(env, hosts, progress).await
}

/// How many found hosts are asked their questions at once: each holds its parsed replies
/// until its facts are read, so this bounds the memory a crowd of hostile hosts can take.
pub const PROBE_HOSTS_AT_ONCE: usize = 8;

/// The candidates among `hosts`, in their order, `PROBE_HOSTS_AT_ONCE` asked at a time, each
/// counted in `progress` once it has answered or given up.
async fn probe_hosts(env: &Env, hosts: Vec<Host>, progress: &SearchProgress) -> Vec<Candidate> {
    use futures_util::StreamExt;
    progress.asking(hosts.len());
    futures_util::stream::iter(hosts.into_iter().map(|h| asked(env, h, progress)))
        .buffered(PROBE_HOSTS_AT_ONCE)
        .filter_map(|c| async move { c })
        .collect()
        .await
}

/// Klipper's parsed config and its main MCU's constants, for the kinematics, bed and MCU chip
/// `detect` reads.
pub const CONFIG_QUERY: &str = "/printer/objects/query?configfile=settings&mcu=mcu_constants";

/// Asks Moonraker what it can see. `None` when it answers none of the questions.
pub async fn probe_host(mr: &dyn Moonraker, host: &Host) -> Option<Facts> {
    let (info, system, update, objects, config) = tokio::join!(
        mr.printer_info(host),
        mr.system_info(host),
        mr.update_status(host),
        mr.objects_list(host),
        mr.get_json(host, CONFIG_QUERY),
    );
    let answers = [
        (MoonrakerProbe::PrinterInfo, info),
        (MoonrakerProbe::SystemInfo, system),
        (MoonrakerProbe::UpdateStatus, update),
        (MoonrakerProbe::ObjectsList, objects),
    ];
    let mut facts: Option<Facts> = None;
    for (kind, answer) in answers {
        // A missing endpoint (no update_manager, say) leaves its facts out.
        if let Ok(v) = answer {
            let f = facts.get_or_insert_with(Facts::new);
            for (k, val) in moonraker_facts(kind, &v) {
                f.insert(k, val);
            }
        }
    }
    if let Some(f) = facts.as_mut() {
        // Only beside an answer above: alone it would make any web server a printer.
        if let Ok(v) = config {
            f.extend(config_facts(&v));
        }
        installed_facts(mr, host, f).await;
    }
    facts
}

/// The facts `detect` reads from a `CONFIG_QUERY` answer: `klipper_kinematics`, `mcu_chip` and
/// `build_volume`. Only those few settings are kept; the rest of the config is dropped here.
pub fn config_facts(v: &Value) -> Facts {
    let mut f = Facts::new();
    let status = v.get("status");
    let settings = status
        .and_then(|s| s.pointer("/configfile/settings"))
        .filter(|s| s.is_object());
    if let Some(k) = settings
        .and_then(|s| s.pointer("/printer/kinematics"))
        .and_then(Value::as_str)
    {
        f.insert("klipper_kinematics".into(), crate::facts::text_fact(k));
    }
    if let Some(chip) = status
        .and_then(|s| s.pointer("/mcu/mcu_constants/MCU"))
        .and_then(Value::as_str)
    {
        f.insert("mcu_chip".into(), crate::facts::text_fact(chip));
    }
    if let Some(volume) = settings.and_then(build_volume) {
        f.insert("build_volume".into(), volume);
    }
    f
}

/// The volume from Klipper's settings, as HelixScreen's `parse_build_volume` reads it: axis travel
/// from `stepper_x`/`stepper_y`, the height from `stepper_z`, and the bed a firmware's own config declares (the Creality K2's
/// `product_param` macro). `None` when neither axis has a positive maximum.
fn build_volume(settings: &Value) -> Option<Value> {
    let read = |section: &str, field: &str| {
        settings
            .get(section)
            .and_then(|s| s.get(field))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let (x_max, y_max) = (
        read("stepper_x", "position_max"),
        read("stepper_y", "position_max"),
    );
    if x_max <= 0.0 && y_max <= 0.0 {
        return None;
    }
    // A macro variable reaches the settings as a string ("350").
    let declared = |key: &str| {
        let v = settings.get("gcode_macro product_param")?.get(key)?;
        let n = match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.parse::<f64>().ok(),
            _ => None,
        }?;
        (n.is_finite() && n > 0.0).then_some(n)
    };
    let (bed_x, bed_y) = match (
        declared("variable_bed_size_x"),
        declared("variable_bed_size_y"),
    ) {
        (Some(x), Some(y)) => (x, y),
        _ => (0.0, 0.0),
    };
    Some(serde_json::json!({
        "x_min": read("stepper_x", "position_min"),
        "x_max": x_max,
        "y_min": read("stepper_y", "position_min"),
        "y_max": y_max,
        "z_max": read("stepper_z", "position_max"),
        "declared_bed_x": bed_x,
        "declared_bed_y": bed_y,
    }))
}

/// Adds what the printer's own files say about HelixScreen to `f`, which holds Moonraker's
/// answers. An install's `release_info.json` decides the version: the update manager's entry can
/// point at an old install's folder. Without one, Z-Mod's `helix = 1` says HelixScreen is
/// installed, version unknown, where a beta-channel install left the update manager no entry.
async fn installed_facts(mr: &dyn Moonraker, host: &Host, f: &mut Facts) {
    let zmod = mr
        .text_file(host, ZMOD_VARIABLES_DIR, ZMOD_VARIABLES_FILE)
        .await
        .ok()
        .map(|text| zmod_helix(&text));
    if let Some(z) = &zmod {
        f.insert(ZMOD_HELIX_FACT.to_string(), Value::Bool(z.shown));
    }
    // Z-Mod runs HelixScreen from its own folder and shares `mod_data` with Forge-X, so there the
    // file can only be what a Forge-X install left behind.
    let on_zmod = f
        .get("klipper_objects")
        .and_then(Value::as_array)
        .is_some_and(|o| o.iter().any(|n| n == "zmod"));
    for dir in RELEASE_INFO_DIRS.iter().filter(|_| !on_zmod) {
        let Ok(info) = mr.json_file(host, dir, RELEASE_INFO_FILE).await else {
            continue;
        };
        let found = release_info_facts(&info);
        if !found.is_empty() {
            f.extend(found);
            return;
        }
    }
    if f.contains_key("helix_installed") {
        return;
    }
    if zmod.is_some_and(|z| z.installed) {
        f.insert("helix_installed".to_string(), Value::Bool(true));
    }
}

async fn asked(env: &Env, host: Host, progress: &SearchProgress) -> Option<Candidate> {
    let found = candidate_for(env, host).await;
    progress.asked();
    found
}

async fn candidate_for(env: &Env, host: Host) -> Option<Candidate> {
    probe_host(env.moonraker.as_ref(), &host)
        .await
        .map(|f| Candidate::new(host, f))
}

/// Looks for printers for `timeout`: mDNS, a sweep of the local /24s and FlashForge UDP run
/// together, and what they find is merged by `Candidate::key`; panels on USB follow.
pub async fn discover(env: &Env, timeout: Duration, progress: &SearchProgress) -> Vec<Candidate> {
    let own = sweep::local_private_ifaces();
    let (announced, swept, flashforge) = tokio::join!(
        mdns::browse(timeout),
        sweep::sweep(env.net.as_ref(), &own, timeout, progress),
        flashforge::scan(timeout),
    );
    let mut hosts: Vec<Host> = Vec::new();
    for h in announced.into_iter().chain(swept) {
        if !hosts.iter().any(|x| endpoint_pair(x) == endpoint_pair(&h)) {
            hosts.push(h);
        }
    }
    let probed = probe_hosts(env, hosts, progress).await;
    let udp = flashforge
        .into_iter()
        .map(|(host, facts)| Candidate::new(host, facts));
    let mut found = merge(probed.into_iter().chain(udp).collect());
    found.extend(usb::scan(env.serial.as_ref()));
    found
}
