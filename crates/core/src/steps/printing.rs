// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether the printer is printing, asked before anything that would end a print: a restart, a
//! G-code command, Moonraker being stopped.

use super::{StepCtx, StepOutcome};
use crate::transport::ssh_russh::sh_quote;
use serde_json::Value;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(60);

/// Klipper's `print_stats.state` values in which nothing is printing.
const IDLE_PRINT_STATES: [&str; 4] = ["standby", "complete", "cancelled", "error"];

pub(crate) const PRINTING_HELP: &str = "Let the print finish or cancel it, then try again.";

/// What the printer says it is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintState {
    Idle,
    /// Klipper's own word for it: `printing`, `paused`, or one this app does not know.
    Printing(String),
    Unread,
}

/// The state in a `print_stats` query answer and, when that holds none, Moonraker's
/// `/server/info`: Klipper that is not `ready` runs no print.
pub fn print_state(stats: Option<&Value>, info: Option<&Value>) -> PrintState {
    if let Some(state) = state_in(stats) {
        return if IDLE_PRINT_STATES.contains(&state) {
            PrintState::Idle
        } else {
            PrintState::Printing(state.into())
        };
    }
    match info
        .and_then(|v| v.get("klippy_state"))
        .and_then(Value::as_str)
    {
        Some(k) if k != "ready" => PrintState::Idle,
        _ => PrintState::Unread,
    }
}

fn state_in(stats: Option<&Value>) -> Option<&str> {
    stats?.pointer("/status/print_stats/state")?.as_str()
}

/// Asks Moonraker on the printer itself for `print_stats`, with curl or else wget. Moonraker
/// trusts its own host where it may not trust this computer.
pub fn print_stats_script(port: u16) -> String {
    format!(
        "u='http://localhost:{port}/printer/objects/query?print_stats'; \
         out=$(curl -s -m 10 \"$u\" 2>/dev/null) && [ -n \"$out\" ] || \
         out=$(wget -q -T 10 -O - \"$u\" 2>/dev/null) && [ -n \"$out\" ] || exit 1; \
         printf '%s' \"$out\""
    )
}

/// Says what runs on the printer when Moonraker does not answer: `moonraker`, else `klipper` and
/// then Klipper's own answer to a `print_stats` query over its API socket (`klippy.py -a`), else
/// `none`. `proc` is where the running processes are listed.
pub fn without_moonraker_script(proc: &str) -> String {
    let ask = r#"import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(10)
s.connect(sys.argv[1])
s.sendall(b'{"id": 1, "method": "objects/query", "params": {"objects": {"print_stats": ["state"]}}}' + b"\x03")
got = b""
while b"\x03" not in got:
    more = s.recv(4096)
    if not more:
        sys.exit(1)
    got += more
sys.stdout.write(got.split(b"\x03")[0].decode())"#;
    format!(
        "k=; a=; for p in {}/[0-9]*; do \
         c=$(tr '\\000' '\\n' < \"$p/cmdline\" 2>/dev/null); \
         printf '%s\\n' \"$c\" | grep -Eq '/moonraker[.]py$|^moonraker([.]py)?$' && {{ echo moonraker; exit 0; }}; \
         printf '%s\\n' \"$c\" | grep -Eq '(^|/)klippy[.]py$' && {{ k=1; \
         a=$(printf '%s\\n' \"$c\" | awk 'n {{ print; exit }} $0 == \"-a\" {{ n = 1 }}'); }}; \
         done; [ -n \"$k\" ] || {{ echo none; exit 0; }}; echo klipper; \
         [ -n \"$a\" ] && python3 -c {} \"$a\" 2>/dev/null; exit 0",
        sh_quote(proc),
        sh_quote(ask),
    )
}

/// What `without_moonraker_script` found.
pub fn state_without_moonraker(out: &str) -> PrintState {
    let (running, answer) = out.split_once('\n').unwrap_or((out, ""));
    match running.trim() {
        // Nothing that could print is running.
        "none" => PrintState::Idle,
        "klipper" => {
            let v: Option<Value> = serde_json::from_str(answer.trim()).ok();
            print_state(v.as_ref().and_then(|v| v.get("result")), None)
        }
        _ => PrintState::Unread,
    }
}

async fn on_printer(ctx: &mut StepCtx<'_>, script: &str) -> Option<String> {
    let ran = match ctx.ssh().await {
        Ok(s) => s.exec(script, None, TIMEOUT).await,
        Err(_) => return None,
    };
    match ran {
        Ok(o) if o.exit == 0 => Some(o.stdout),
        Ok(_) => None,
        Err(_) => {
            ctx.drop_ssh();
            None
        }
    }
}

/// The `print_stats` answer read on the printer over SSH, `None` when it could not be read.
async fn print_stats_over_ssh(ctx: &mut StepCtx<'_>) -> Option<Value> {
    let out = on_printer(ctx, &print_stats_script(ctx.host.moonraker_port)).await?;
    let v: Value = serde_json::from_str(&out).ok()?;
    // Over HTTP, Moonraker wraps its answer in `result`.
    let v = v.get("result").cloned().unwrap_or(v);
    state_in(Some(&v))?;
    Some(v)
}

/// What Moonraker says the printer is doing: asked on the printer over SSH first, then from
/// this computer.
pub(crate) async fn ask_moonraker(ctx: &mut StepCtx<'_>) -> PrintState {
    let stats = match print_stats_over_ssh(ctx).await {
        Some(v) => Some(v),
        None => ctx
            .env
            .moonraker
            .get_json(ctx.host, "/printer/objects/query?print_stats")
            .await
            .ok(),
    };
    // Klipper that is not ready answers the query with an empty `print_stats`; its
    // `klippy_state` then says whether anything can be printing.
    let info = if state_in(stats.as_ref()).is_some() {
        None
    } else {
        ctx.env
            .moonraker
            .get_json(ctx.host, "/server/info")
            .await
            .ok()
    };
    print_state(stats.as_ref(), info.as_ref())
}

/// Checks the printer right before the step sends it something that would end a print.
/// `Some` is the step's refusal: nothing was sent, and the step can be tried again. With
/// Moonraker not running, as on a firmware that has none yet, the printer's processes and
/// Klipper's own socket answer instead; a Moonraker that runs and does not answer refuses.
pub(crate) async fn refuse_while_printing(ctx: &mut StepCtx<'_>) -> Option<StepOutcome> {
    let mut state = ask_moonraker(ctx).await;
    // A Moonraker that answers anything is running: only its own word on the print counts.
    let silent = ctx
        .env
        .moonraker
        .get_json(ctx.host, "/server/info")
        .await
        .is_err();
    if state == PrintState::Unread && silent {
        if let Some(out) = on_printer(ctx, &without_moonraker_script("/proc")).await {
            state = state_without_moonraker(&out);
            ctx.log(format!(
                "Moonraker does not say whether the printer is printing; running there: {}",
                out.lines().next().unwrap_or("unknown")
            ));
        }
    }
    let (reason, help) = match state {
        PrintState::Idle => return None,
        PrintState::Printing(doing) => (
            format!("the printer is {doing}, and this step would end the print"),
            PRINTING_HELP,
        ),
        PrintState::Unread => (
            "the installer could not read whether the printer is printing, and this step would \
             end a print"
                .into(),
            "Check the printer is on and its web page opens, then try again.",
        ),
    };
    ctx.nothing_sent();
    ctx.log(format!("not sent: {reason}"));
    Some(StepOutcome::Failed {
        reason,
        help: Some(help.into()),
    })
}

/// The scripts below run on the printer (Linux); they are checked against a real shell here.
#[cfg(all(test, target_os = "linux"))]
mod printer_shell {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::path::Path;

    fn process(proc: &Path, pid: u32, cmdline: &str) {
        fs::create_dir_all(proc.join(pid.to_string())).unwrap();
        fs::write(proc.join(format!("{pid}/cmdline")), cmdline).unwrap();
    }

    fn state(proc: &Path) -> PrintState {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(without_moonraker_script(proc.to_str().unwrap()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        state_without_moonraker(&String::from_utf8_lossy(&out.stdout))
    }

    #[test]
    fn klipper_says_over_its_socket_whether_it_prints() {
        let t = tempfile::tempdir().unwrap();
        let proc = t.path().join("proc");
        process(&proc, 1, "/bin/sh\0/etc/init.d/rcS\0");
        assert_eq!(state(&proc), PrintState::Idle, "nothing that prints runs");

        let sock = t.path().join("klippy_uds");
        let klippy = format!(
            "python3\0/opt/klipper/klippy/klippy.py\0-a\0{}\0",
            sock.display()
        );
        process(&proc, 2, &klippy);
        assert_eq!(state(&proc), PrintState::Unread, "no one answers there");

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let klipper = std::thread::spawn(move || {
            for said in ["printing", "standby"] {
                let (mut c, _) = listener.accept().unwrap();
                let mut got = Vec::new();
                let mut b = [0u8];
                while c.read(&mut b).unwrap() == 1 && b[0] != 3 {
                    got.push(b[0]);
                }
                let q: Value = serde_json::from_slice(&got).unwrap();
                assert_eq!(q["method"], "objects/query");
                let a = serde_json::json!({"id": q["id"], "result": {
                    "eventtime": 1.0, "status": {"print_stats": {"state": said}}}});
                c.write_all(format!("{a}\x03").as_bytes()).unwrap();
            }
        });
        assert_eq!(state(&proc), PrintState::Printing("printing".into()));
        assert_eq!(state(&proc), PrintState::Idle);
        klipper.join().unwrap();

        process(&proc, 3, "python3\0/opt/moonraker/moonraker/moonraker.py\0");
        assert_eq!(state(&proc), PrintState::Unread, "Moonraker runs");
    }
}
