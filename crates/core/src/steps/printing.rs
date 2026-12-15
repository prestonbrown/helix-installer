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

pub(crate) const UNREAD_HELP: &str =
    "Wait until the printer has started and shows no print, then try again.";

/// What the printer says it is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintState {
    Idle,
    /// Klipper's own word for it: `printing`, `paused`, or one this app does not know.
    Printing(String),
    Unread,
}

/// The state in a `print_stats` query answer and, when that holds none, Moonraker's
/// `/server/info`. Only a Klipper that says it has stopped (`stops_prints`) runs no print:
/// Moonraker also reports `disconnected` and `startup` while it has yet to connect to a Klipper
/// that prints.
pub fn print_state(stats: Option<&Value>, info: Option<&Value>) -> PrintState {
    if let Some(state) = state_in(stats) {
        return if IDLE_PRINT_STATES.contains(&state) {
            PrintState::Idle
        } else {
            PrintState::Printing(state.into())
        };
    }
    match klippy_state(info) {
        Some(k) if stops_prints(k) => PrintState::Idle,
        _ => PrintState::Unread,
    }
}

fn klippy_state(info: Option<&Value>) -> Option<&str> {
    info?.get("klippy_state")?.as_str()
}

/// Klipper's own states in which no print can run.
fn stops_prints(klipper: &str) -> bool {
    matches!(klipper, "shutdown" | "error")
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

/// `grep -E` pattern for the argument that makes a process Moonraker: its script, its entry
/// point, or the module after `-m`.
pub(crate) const MOONRAKER_ARG: &str = "/moonraker[.]py$|^moonraker([.](py|moonraker))?$";

/// Says what runs on the printer, one line each: `moonraker`, and `klipper` followed by that
/// Klipper's own answer to a state query over its API socket (`klippy.py -a`), or by nothing
/// when it gave none. `proc` is where the running processes are listed.
pub fn processes_script(proc: &str) -> String {
    let ask = r#"import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(10)
s.connect(sys.argv[1])
s.sendall(b'{"id": 1, "method": "objects/query", "params": {"objects": {"webhooks": ["state"], "print_stats": ["state"]}}}' + b"\x03")
got = b""
while b"\x03" not in got:
    more = s.recv(4096)
    if not more:
        sys.exit(1)
    got += more
sys.stdout.write(got.split(b"\x03")[0].decode())"#;
    // Klipper's own interpreter asks where the printer has no `python3` on the PATH.
    format!(
        "q={ask}; for p in {proc}/[0-9]*; do \
         c=$(tr '\\000' '\\n' < \"$p/cmdline\" 2>/dev/null); \
         printf '%s\\n' \"$c\" | grep -Eq '{MOONRAKER_ARG}' && echo moonraker; \
         printf '%s\\n' \"$c\" | grep -Eq '(^|/)klippy[.]py$' || continue; \
         a=$(printf '%s\\n' \"$c\" | awk 'n {{ print; exit }} \
         /^--api-server=/ {{ sub(/^[^=]*=/, \"\"); print; exit }} \
         $0 == \"-a\" || $0 == \"--api-server\" {{ n = 1 }}'); r=; \
         [ -n \"$a\" ] && {{ r=$(python3 -c \"$q\" \"$a\" 2>/dev/null) || \
         r=$(\"$p/exe\" -c \"$q\" \"$a\" 2>/dev/null); }}; \
         printf 'klipper %s\\n' \"$r\"; done; exit 0",
        ask = sh_quote(ask),
        proc = sh_quote(proc),
    )
}

/// What `processes_script` found.
#[derive(Debug, PartialEq, Eq)]
pub struct Processes {
    pub moonraker: bool,
    /// What each running Klipper said it is doing.
    pub klippers: Vec<PrintState>,
}

impl Processes {
    pub fn parse(out: &str) -> Processes {
        Processes {
            moonraker: out.lines().any(|l| l == "moonraker"),
            klippers: out
                .lines()
                .filter_map(|l| l.strip_prefix("klipper"))
                .map(klipper_says)
                .collect(),
        }
    }

    /// A printer with no Klipper running prints nothing. With several, one that prints or does
    /// not say decides: a restart of the printer ends all of them.
    pub fn print_state(&self) -> PrintState {
        let busy = |p: &&PrintState| matches!(p, PrintState::Printing(_));
        let k = &self.klippers;
        k.iter()
            .find(busy)
            .or_else(|| k.iter().find(|p| **p == PrintState::Unread))
            .cloned()
            .unwrap_or(PrintState::Idle)
    }
}

/// Klipper's answer over its socket. One that stopped keeps no `print_stats`, or an old one, so
/// its own state comes first.
fn klipper_says(answer: &str) -> PrintState {
    let v: Option<Value> = serde_json::from_str(answer.trim()).ok();
    let result = v.as_ref().and_then(|v| v.get("result"));
    let own = result
        .and_then(|r| r.pointer("/status/webhooks/state"))
        .and_then(Value::as_str);
    match own {
        Some(k) if stops_prints(k) => PrintState::Idle,
        _ => print_state(result, None),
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

/// What Moonraker says the printer is doing, asked on the printer over SSH first, then from this
/// computer, and its `/server/info` when that names no state. `None` there with no state read
/// means Moonraker does not answer.
async fn ask_moonraker(ctx: &mut StepCtx<'_>) -> (PrintState, Option<Value>) {
    let stats = match print_stats_over_ssh(ctx).await {
        Some(v) => Some(v),
        None => ctx
            .env
            .moonraker
            .get_json(ctx.host, "/printer/objects/query?print_stats")
            .await
            .ok(),
    };
    let info = if state_in(stats.as_ref()).is_some() {
        None
    } else {
        ctx.env
            .moonraker
            .get_json(ctx.host, "/server/info")
            .await
            .ok()
    };
    (print_state(stats.as_ref(), info.as_ref()), info)
}

/// How long a Moonraker that has yet to connect to Klipper is waited for.
const CONNECT_WAIT: Duration = Duration::from_secs(30);
const CONNECT_POLL: Duration = Duration::from_secs(2);

/// What the printer is doing. Moonraker's word on the print counts first. When it has none, as
/// right after it starts or on a firmware without it, the printer's processes and Klipper's own
/// socket answer; when they cannot either, Moonraker gets `CONNECT_WAIT` to connect.
pub(crate) async fn read(ctx: &mut StepCtx<'_>) -> PrintState {
    let began = ctx.env.clock.now();
    loop {
        let (state, info) = ask_moonraker(ctx).await;
        if state != PrintState::Unread {
            return state;
        }
        // Connected to Klipper and still without a word on the print: asking again adds nothing,
        // and a printer with no Klipper process to find has it elsewhere.
        let ready = klippy_state(info.as_ref()) == Some("ready");
        if let Some(out) = on_printer(ctx, &processes_script("/proc")).await {
            let found = Processes::parse(&out);
            let state = found.print_state();
            ctx.log(format!(
                "Moonraker does not say whether the printer is printing; on the printer, \
                 Moonraker runs: {}, Klipper processes: {}, which say: {state:?}",
                found.moonraker,
                found.klippers.len()
            ));
            if state != PrintState::Unread && !(ready && found.klippers.is_empty()) {
                return state;
            }
            if info.is_none() && !found.moonraker {
                return PrintState::Unread;
            }
        }
        let waited = ctx.env.clock.now().duration_since(began);
        if ready || waited.map_or(true, |w| w >= CONNECT_WAIT) {
            return PrintState::Unread;
        }
        ctx.env.clock.sleep(CONNECT_POLL).await;
    }
}

/// Checks the printer right before the step sends it something that would end a print.
/// `Some` is the step's refusal: nothing was sent, and the step can be tried again.
pub(crate) async fn refuse_while_printing(ctx: &mut StepCtx<'_>) -> Option<StepOutcome> {
    let state = read(ctx).await;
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
            UNREAD_HELP,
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
        processes(proc).print_state()
    }

    fn processes(proc: &Path) -> Processes {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(processes_script(proc.to_str().unwrap()))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        Processes::parse(&String::from_utf8_lossy(&out.stdout))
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
            for said in [
                serde_json::json!({"webhooks": {"state": "ready"}, "print_stats": {"state": "printing"}}),
                serde_json::json!({"webhooks": {"state": "ready"}, "print_stats": {"state": "standby"}}),
                // A config error: Klipper runs and has no print_stats.
                serde_json::json!({"webhooks": {"state": "error"}, "print_stats": {}}),
                serde_json::json!({"webhooks": {"state": "shutdown"}, "print_stats": {"state": "printing"}}),
                serde_json::json!({"webhooks": {"state": "startup"}, "print_stats": {}}),
            ] {
                let (mut c, _) = listener.accept().unwrap();
                let mut got = Vec::new();
                let mut b = [0u8];
                while c.read(&mut b).unwrap() == 1 && b[0] != 3 {
                    got.push(b[0]);
                }
                let q: Value = serde_json::from_slice(&got).unwrap();
                assert_eq!(q["method"], "objects/query");
                assert!(q["params"]["objects"].get("webhooks").is_some());
                let a = serde_json::json!({"id": q["id"], "result": {
                    "eventtime": 1.0, "status": said}});
                c.write_all(format!("{a}\x03").as_bytes()).unwrap();
            }
        });
        assert_eq!(state(&proc), PrintState::Printing("printing".into()));
        assert_eq!(state(&proc), PrintState::Idle);
        assert_eq!(state(&proc), PrintState::Idle, "a config error");
        assert_eq!(state(&proc), PrintState::Idle, "shut down");
        assert_eq!(state(&proc), PrintState::Unread, "starting");
        klipper.join().unwrap();
    }

    #[test]
    fn moonraker_is_known_by_its_script_its_entry_point_or_its_module() {
        for (cmdline, is) in [
            ("python3\0/opt/moonraker/moonraker/moonraker.py\0", true),
            (
                "/usr/bin/python3\0-m\0moonraker.moonraker\0-d\0/etc/klipper\0",
                true,
            ),
            ("python3\0-m\0moonraker\0", true),
            ("tail\0-f\0/board-resource/moonraker.log\0", false),
        ] {
            let t = tempfile::tempdir().unwrap();
            process(t.path(), 7, cmdline);
            assert_eq!(processes(t.path()).moonraker, is, "{cmdline:?}");
        }
    }
}
