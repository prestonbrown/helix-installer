// SPDX-License-Identifier: GPL-3.0-or-later

//! `probe`: read facts from Moonraker, an SSH command or a port on the run's host, or from the
//! board on the run's USB port.

use super::{esp32, StepCtx, StepOutcome};
use crate::facts::Facts;
use crate::manifest::{MoonrakerProbe, Probe, SerialProbe};
use crate::runner::Input;
use serde_json::Value;
use std::time::Duration;

const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const TCP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn run(ctx: &mut StepCtx<'_>, probe: &Probe) -> StepOutcome {
    let found = match gather(ctx, probe).await {
        Ok(f) => f,
        Err(stop) => return stop,
    };
    match ctx.record_probe(found) {
        Ok(()) => StepOutcome::Done,
        Err(stop) => stop,
    }
}

/// A `serial` probe step: it names the port and opens it only once the user goes ahead, since
/// opening it restarts whatever is plugged in there.
pub async fn serial(
    ctx: &mut StepCtx<'_>,
    probe: SerialProbe,
    input: Option<Input>,
) -> StepOutcome {
    let SerialProbe::Esp32 = probe;
    let port = match esp32::run_port(ctx) {
        Ok(p) => p,
        Err(stop) => return stop,
    };
    if !matches!(input, Some(Input::Next)) {
        return esp32::confirm_open(ctx, &port);
    }
    ctx.session.confirmed_port = Some(port.clone());
    let found = match esp32::probe(ctx, &port).await {
        Ok(f) => f,
        Err(stop) => return stop,
    };
    match ctx.record_probe(found) {
        Ok(()) => StepOutcome::Done,
        Err(stop) => stop,
    }
}

async fn gather(ctx: &mut StepCtx<'_>, probe: &Probe) -> Result<Facts, StepOutcome> {
    match probe {
        Probe::Moonraker { moonraker } => {
            let (mr, host) = (&ctx.env.moonraker, ctx.host);
            let answer = match moonraker {
                MoonrakerProbe::PrinterInfo => mr.printer_info(host).await,
                MoonrakerProbe::SystemInfo => mr.system_info(host).await,
                MoonrakerProbe::UpdateStatus => mr.update_status(host).await,
                MoonrakerProbe::ObjectsList => mr.objects_list(host).await,
            };
            answer
                .map(|v| moonraker_facts(*moonraker, &v))
                .map_err(|e| StepOutcome::failed(format!("Moonraker did not answer: {e}")))
        }
        Probe::Ssh { ssh, fact } => {
            let session = match ctx.ssh().await {
                Ok(s) => s,
                Err(e) => {
                    return Err(StepOutcome::failed(format!(
                        "could not log in over SSH: {e}"
                    )))
                }
            };
            match session.exec(ssh, None, SSH_PROBE_TIMEOUT).await {
                Ok(out) if out.exit == 0 => {
                    Ok(Facts::from([(fact.clone(), ssh_fact(out.stdout.trim()))]))
                }
                Ok(out) => Err(StepOutcome::failed(format!(
                    "{ssh} exited with {}: {}",
                    out.exit,
                    out.stderr.trim()
                ))),
                Err(e) => {
                    ctx.drop_ssh();
                    Err(StepOutcome::failed(format!("{ssh} did not run: {e}")))
                }
            }
        }
        Probe::TcpPort { tcp_port, fact } => {
            let open = ctx
                .env
                .net
                .tcp_banner(ctx.host, *tcp_port, TCP_PROBE_TIMEOUT)
                .await
                .is_ok();
            Ok(Facts::from([(fact.clone(), Value::Bool(open))]))
        }
        Probe::Serial { .. } => Err(StepOutcome::failed(
            "a serial probe runs only as its own step, once the user has confirmed the port",
        )),
    }
}

/// An SSH probe's output as a fact: `yes`/`true` and `no`/`false` are booleans, so a shell
/// test can set a flag such as `helix_installed`; anything else is the text.
fn ssh_fact(text: &str) -> Value {
    match text {
        "yes" | "true" => Value::Bool(true),
        "no" | "false" => Value::Bool(false),
        _ => Value::String(text.to_string()),
    }
}

fn str_at(v: &Value, path: &[&str]) -> Option<Value> {
    path.iter()
        .try_fold(v, |v, k| v.get(*k))
        .and_then(Value::as_str)
        .map(|s| Value::String(s.to_string()))
}

/// The facts a Moonraker answer (its `result` object) gives. Any answer at all proves Moonraker
/// is running.
pub fn moonraker_facts(kind: MoonrakerProbe, v: &Value) -> Facts {
    let mut f = Facts::from([("has_moonraker".to_string(), Value::Bool(true))]);
    let mut put = |key: &str, val: Option<Value>| {
        if let Some(val) = val {
            f.insert(key.to_string(), val);
        }
    };
    match kind {
        MoonrakerProbe::PrinterInfo => {
            put("klipper_hostname", str_at(v, &["hostname"]));
            put("klipper_state", str_at(v, &["state"]));
        }
        MoonrakerProbe::SystemInfo => {
            put(
                "cpu_arch",
                str_at(v, &["system_info", "cpu_info", "processor"]),
            );
            // The board's device-tree model ("Raspberry Pi 4 Model B Rev 1.4").
            put(
                "cpu_model",
                str_at(v, &["system_info", "cpu_info", "model"]),
            );
            put(
                "os_distribution",
                str_at(v, &["system_info", "distribution", "name"]),
            );
            put(
                "os_codename",
                v.pointer("/system_info/distribution/codename")
                    .and_then(Value::as_str)
                    .map(crate::facts::text_fact),
            );
            // Vendor forks (QIDI) name the machine here; upstream Moonraker sends no such field.
            put(
                "machine_name",
                v.pointer("/system_info/machine_name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty())
                    .map(crate::facts::text_fact),
            );
            let services = v
                .pointer("/system_info/available_services")
                .filter(|s| s.is_array());
            if services.is_some_and(|s| {
                s.as_array()
                    .is_some_and(|a| a.iter().any(|n| n == "helixscreen"))
            }) {
                put("helix_installed", Some(Value::Bool(true)));
            }
            put("services", services.cloned());
        }
        MoonrakerProbe::UpdateStatus => {
            if let Some(helix) = v.pointer("/version_info/helixscreen") {
                put("helix_installed", Some(Value::Bool(true)));
                put("helix_version", str_at(helix, &["version"]));
                put(UPDATE_ENTRY_FACT, Some(Value::Bool(true)));
            }
        }
        MoonrakerProbe::ObjectsList => {
            let names = v.get("objects").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter(|o| o.is_string())
                    .cloned()
                    .collect::<Vec<_>>()
            });
            put("klipper_objects", names.map(Value::Array));
        }
    }
    f
}

/// Set when Moonraker's update manager has a `helixscreen` entry. A beta-channel install writes
/// that entry commented out, so Moonraker cannot update it.
pub const UPDATE_ENTRY_FACT: &str = "helix_update_entry";

/// The folders, relative to Moonraker's file roots, where a HelixScreen install keeps its
/// `release_info.json`: Forge-X's payload under the config root. Every other install folder
/// (`~/helixscreen`, `/usr/data/helixscreen`, `/user-resource/helixscreen`, Z-Mod's
/// `/srv/helixscreen`) lies outside every root Moonraker serves, so only an SSH login reads it.
pub const RELEASE_INFO_DIRS: &[&str] = &["config/mod_data/helixscreen"];
pub const RELEASE_INFO_FILE: &str = "release_info.json";

/// Z-Mod's settings file, under the config root.
pub const ZMOD_VARIABLES_DIR: &str = "config/mod_data";
pub const ZMOD_VARIABLES_FILE: &str = "variables.cfg";

/// Whether HelixScreen is the screen Z-Mod shows in place of the stock one. Absent when the
/// printer has no Z-Mod settings file.
pub const ZMOD_HELIX_FACT: &str = "zmod_helix";

/// What Z-Mod's `variables.cfg` says about HelixScreen. The file names no version.
pub struct ZmodHelix {
    /// `helix = 1`: HelixScreen is installed and picked as the replacement screen.
    pub installed: bool,
    /// It is also the screen shown: `display_off = 0` brings the stock screen back and leaves
    /// `helix` alone.
    pub shown: bool,
}

pub fn zmod_helix(variables: &str) -> ZmodHelix {
    let value = |key: &str| {
        variables
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim())
    };
    let installed = value("helix") == Some("1");
    ZmodHelix {
        installed,
        shown: installed && value("display_off") != Some("0"),
    }
}

/// The facts a HelixScreen `release_info.json` gives: installed, and the version it names.
/// Empty when the file is not HelixScreen's.
pub fn release_info_facts(info: &Value) -> Facts {
    let mut f = Facts::new();
    if info.get("project_name").and_then(Value::as_str) != Some("helixscreen") {
        return f;
    }
    f.insert("helix_installed".to_string(), Value::Bool(true));
    // The file names the tag ("v1.2.0"); Moonraker's update manager gives the bare version.
    let version = info
        .get("version")
        .and_then(Value::as_str)
        .map(|v| v.strip_prefix('v').unwrap_or(v));
    if let Some(v) = version.filter(|v| !v.is_empty()) {
        f.insert("helix_version".to_string(), Value::String(v.to_string()));
    }
    f
}

/// Whether Moonraker's `machine.system_info` answer shows the HelixScreen service active;
/// `None` when it lists no such service (init.d printers, or not installed yet).
pub fn helix_service_active(system_info: &Value) -> Option<bool> {
    system_info
        .pointer("/system_info/service_state/helixscreen")
        .map(|s| s.get("active_state").and_then(Value::as_str) == Some("active"))
}
