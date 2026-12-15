// SPDX-License-Identifier: GPL-3.0-or-later

//! `moonraker_gcode` and `moonraker_update`: one request each to the run's Moonraker.

use super::{printing, StepCtx, StepOutcome};
use crate::run_state::DoneKind;
use crate::version::ReleaseVersion;

/// The update manager entry HelixScreen's installer writes.
const HELIX_ENTRY: &str = "helixscreen";

/// Sends one G-code command, never to a printer that is printing: the commands recipes send
/// (ZMOD's screen and plugin switches) restart it.
pub async fn gcode(ctx: &mut StepCtx<'_>, script: &str) -> StepOutcome {
    if let Some(refused) = printing::refuse_while_printing(ctx).await {
        return refused;
    }
    match ctx.env.moonraker.gcode(ctx.host, script).await {
        Ok(()) => StepOutcome::Done,
        Err(e) => StepOutcome::failed(format!("Moonraker did not run {script}: {e}")),
    }
}

pub async fn update(ctx: &mut StepCtx<'_>, name: &str) -> StepOutcome {
    if name == HELIX_ENTRY {
        if let Some(done) = up_to_date(ctx).await {
            return done;
        }
    }
    // Moonraker refuses an update only while it is connected to a Klipper that prints.
    if let Some(refused) = printing::refuse_while_printing(ctx).await {
        return refused;
    }
    match ctx.env.moonraker.update_upgrade(ctx.host, name).await {
        Ok(()) => StepOutcome::Done,
        Err(e) => StepOutcome::failed(format!("Moonraker could not update {name}: {e}")),
    }
}

/// Ends the run up to date when the version Moonraker would install is not newer than the
/// installed one (`helix_version`, which the install's own release_info.json decides): an entry
/// pointing at an old install's folder offers a downgrade. `None` when either is unknown.
async fn up_to_date(ctx: &mut StepCtx<'_>) -> Option<StepOutcome> {
    let status = ctx.env.moonraker.update_status(ctx.host).await.ok()?;
    let offered = status
        .pointer("/version_info/helixscreen/remote_version")
        .and_then(|v| v.as_str())
        .and_then(ReleaseVersion::parse)?;
    let installed = ctx
        .facts
        .get("helix_version")
        .and_then(|v| v.as_str())
        .and_then(ReleaseVersion::parse)?;
    if offered > installed {
        return None;
    }
    ctx.log(format!(
        "Moonraker offers HelixScreen {offered}; {installed} is installed, so nothing is updated"
    ));
    Some(StepOutcome::Complete {
        note: format!(
            "HelixScreen {installed} is installed, and Moonraker offers {offered}, which is not newer"
        ),
        kind: DoneKind::UpToDate,
    })
}
