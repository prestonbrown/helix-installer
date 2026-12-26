// SPDX-License-Identifier: GPL-3.0-or-later

//! `ssh_login`: finds a login the printer accepts and holds it in the runner's memory.

use super::{StepCtx, StepOutcome};
use crate::manifest::Login;
use crate::runner::Input;
use crate::transport::TransportError;
use std::time::Duration;

const ID_TIMEOUT: Duration = Duration::from_secs(15);

/// Tries each of the recipe's `logins` once, in order. When all are refused the user is asked
/// (if the recipe allows) and gets `USER_LOGIN_TRIES` attempts. Records `ssh_user` and `needs_sudo`.
/// A printer that does not answer over SSH, or whose Moonraker does not answer yet, is waited
/// for up to `BACK_WAIT`, as after a restart.
pub async fn run(
    ctx: &mut StepCtx<'_>,
    logins: &[Login],
    ask_if_failed: bool,
    input: Option<Input>,
) -> StepOutcome {
    if let Some(Input::Login(login)) = input {
        ctx.session.login_tries += 1;
        return match ctx.try_login(login).await {
            Ok(()) => finish(ctx).await,
            Err(TransportError::Auth) => ctx.refused_login(),
            Err(e) => ctx.login_error(e),
        };
    }
    if input.is_none() {
        ctx.session.login_tries = 0;
    }
    // Shown first, so the screen says what it waits for; the wait itself is the next call.
    let waiting = std::mem::take(&mut ctx.session.waiting_back);
    let start = ctx.env.clock.now();
    let mut held = false;
    loop {
        // Once a login is held, only Moonraker is still waited for.
        let tried = if held {
            Ok(true)
        } else {
            try_logins(ctx, logins).await
        };
        held = matches!(tried, Ok(true));
        let back = match &tried {
            Err(TransportError::Unreachable(_) | TransportError::Timeout) => false,
            Ok(true) => moonraker_back(ctx).await,
            _ => true,
        };
        let waited = ctx
            .env
            .clock
            .now()
            .duration_since(start)
            .unwrap_or_default();
        if back || (waiting && waited >= BACK_WAIT) {
            match tried {
                Ok(true) => return finish(ctx).await,
                Ok(false) => break,
                Err(e) => return ctx.login_error(e),
            }
        }
        if !waiting {
            ctx.log("the printer does not answer yet: waiting for it to come back");
            ctx.session.waiting_back = true;
            return StepOutcome::Progress {
                title: BACK_TITLE.into(),
                detail: None,
                fraction: None,
            };
        }
        if ctx.live.stopping_now() {
            return StepOutcome::failed("stopped");
        }
        ctx.env.clock.sleep(BACK_POLL).await;
    }
    if ask_if_failed {
        let first = logins.first().map(|l| l.user.as_str());
        return StepOutcome::NeedInput(ctx.login_prompt(first));
    }
    StepOutcome::Failed {
        reason: "the printer refused every known login".into(),
        help: ctx.login_help(),
    }
}

/// How long a login waits for a printer that does not answer, as right after a restart.
const BACK_WAIT: Duration = Duration::from_secs(90);
const BACK_POLL: Duration = Duration::from_secs(3);
const BACK_TITLE: &str = "Waiting for your printer to come back";

/// Tries each of `logins` once, in order: `Ok(true)` holds one, `Ok(false)` when every one was
/// refused, an error when the printer could not be asked.
async fn try_logins(ctx: &mut StepCtx<'_>, logins: &[Login]) -> Result<bool, TransportError> {
    for login in logins {
        match ctx.try_login(login.clone()).await {
            Ok(()) => return Ok(true),
            Err(TransportError::Auth) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// Moonraker answers, or the printer was not found running it.
async fn moonraker_back(ctx: &mut StepCtx<'_>) -> bool {
    let expected = ctx.facts.get("has_moonraker") == Some(&serde_json::Value::Bool(true));
    !expected
        || ctx
            .env
            .moonraker
            .get_json(ctx.host, "/server/info")
            .await
            .is_ok()
}

/// Records who the held login is and whether its commands need sudo.
async fn finish(ctx: &mut StepCtx<'_>) -> StepOutcome {
    ctx.session.login_tries = 0;
    let Some(user) = ctx.login().map(|l| l.user.clone()) else {
        return StepOutcome::failed("no SSH login is held");
    };
    let uid = match ctx.ssh().await {
        Ok(s) => s.exec("id -u", None, ID_TIMEOUT).await,
        Err(e) => Err(e),
    };
    match uid {
        Ok(out) if out.exit == 0 => match out.stdout.trim().parse::<u32>() {
            Ok(uid) => {
                ctx.facts.insert("ssh_user".into(), user.into());
                ctx.facts.insert("needs_sudo".into(), (uid != 0).into());
                StepOutcome::Done
            }
            Err(_) => StepOutcome::failed(format!(
                "could not tell which user the login is: id -u printed {:?}",
                out.stdout.trim()
            )),
        },
        Ok(out) => StepOutcome::failed(format!(
            "could not tell which user the login is: id -u exited with {}",
            out.exit
        )),
        Err(e) => {
            ctx.drop_ssh();
            StepOutcome::failed(format!("could not tell which user the login is: {e}"))
        }
    }
}
