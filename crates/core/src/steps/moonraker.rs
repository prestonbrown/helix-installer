// SPDX-License-Identifier: GPL-3.0-or-later

//! `moonraker_gcode` and `moonraker_update`: one request each to the run's Moonraker.

use super::wait_for::{booted_since, unix_secs};
use super::{printing, StepCtx, StepOutcome};
use crate::run_state::DoneKind;
use crate::transport::TransportError;
use crate::version::ReleaseVersion;
use std::time::Duration;

/// The update manager entry HelixScreen's installer writes.
const HELIX_ENTRY: &str = "helixscreen";

/// How long a printer that left a command unanswered gets to come back from a restart.
const RESTART_WINDOW: Duration = Duration::from_secs(240);
const RESTART_POLL: Duration = Duration::from_secs(3);

/// Sends one G-code command, never to a printer that is printing: the commands recipes send
/// (ZMOD's screen and plugin switches) restart it.
pub async fn gcode(ctx: &mut StepCtx<'_>, script: &str) -> StepOutcome {
    if let Some(refused) = printing::refuse_while_printing(ctx).await {
        return refused;
    }
    let sent = unix_secs(ctx.env.clock.now());
    match ctx.env.moonraker.gcode(ctx.host, script).await {
        Ok(()) => StepOutcome::Done,
        // A command that restarts the printer takes its own answer down with it; Moonraker
        // answers 503 for one Klipper left pending.
        Err(TransportError::Timeout | TransportError::Protocol(_) | TransportError::Http(503))
            if restarted_since(ctx, sent).await =>
        {
            ctx.log(format!(
                "{script} got no answer, and the printer has restarted since it was sent"
            ));
            StepOutcome::Done
        }
        Err(e) => StepOutcome::failed(format!(
            "Moonraker did not run {script}: {e}. If the printer has restarted, it may have a new \
             address: search for printers again."
        )),
    }
}

/// True once the printer answers with a boot later than `sent`; false when it has not within
/// `RESTART_WINDOW`.
async fn restarted_since(ctx: &mut StepCtx<'_>, sent: f64) -> bool {
    let (env, host) = (ctx.env, ctx.host);
    let start = env.clock.now();
    while !booted_since(env, host, sent).await {
        let waited = env.clock.now().duration_since(start).unwrap_or_default();
        if waited >= RESTART_WINDOW || ctx.live.stopping_now() {
            return false;
        }
        env.clock.sleep(RESTART_POLL).await;
    }
    true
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
