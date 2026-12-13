// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-process SSH server whose "shell" understands exactly the command shapes the
//! transport sends (upload, size check, detach-tool probes, detached launch, sudo, `tail -c`, liveness)
//! plus a table of canned commands. Files live under a temp dir standing in for `/`, so
//! uploads and job logs are real bytes on disk. It records every command line and every
//! byte fed to sudo so tests can prove where a secret went.

#![allow(dead_code)]

use helix_installer_core::transport::ssh_russh::SBIN_PATH;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg, Response, Session};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet, Preferred};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub enum JobStep {
    Write(String),
    Bytes(Vec<u8>),
    /// Blocks the job until the test calls `notify_one` on it.
    Wait(Arc<Notify>),
    /// The job's process dies here: no exit marker, and its pid stops answering.
    Die,
}

#[derive(Clone)]
pub struct Job {
    pub steps: Vec<JobStep>,
    pub exit: i32,
}

#[derive(Clone)]
pub struct ServerCfg {
    pub user: String,
    pub password: String,
    /// Offer only keyboard-interactive, like some dropbear builds.
    pub kbd_interactive_only: bool,
    pub host_key_seed: u8,
    pub has_setsid: bool,
    pub has_nohup: bool,
    /// The launch line exits 0 but the job never starts: `Some("")` leaves no log at all,
    /// `Some(text)` leaves a log holding only `text`.
    pub broken_launch: Option<String>,
    /// `mv` of an uploaded `.part` fails, leaving the `.part` for the cleanup to remove.
    pub fail_mv: bool,
    pub sudo_password: String,
    /// sudo refuses without a tty (`Defaults requiretty`).
    pub sudo_requiretty: bool,
    /// Drops the last byte of every upload, so a size check has something to catch.
    pub truncate_uploads: bool,
    /// Negotiate only 2015-era algorithms: dh group14-sha1, aes128-cbc, hmac-sha1.
    pub legacy_only: bool,
    /// Public keys `user` may log in with; the publickey method is offered when any are set.
    pub authorized_keys: Vec<PublicKey>,
    /// Offer the publickey method even with no authorized keys.
    pub offer_publickey: bool,
    /// Refused attempts before the server hangs up, as OpenSSH's MaxAuthTries does.
    pub max_auth_attempts: Option<usize>,
    /// A `cat -- <file>` read never answers, as a printer whose disk hangs.
    pub stall_downloads: bool,
}

impl Default for ServerCfg {
    fn default() -> Self {
        ServerCfg {
            user: "root".into(),
            password: "creality_2023".into(),
            kbd_interactive_only: false,
            host_key_seed: 1,
            has_setsid: true,
            has_nohup: true,
            broken_launch: None,
            fail_mv: false,
            sudo_password: "makerbase".into(),
            sudo_requiretty: false,
            truncate_uploads: false,
            legacy_only: false,
            authorized_keys: Vec::new(),
            offer_publickey: false,
            max_auth_attempts: None,
            stall_downloads: false,
        }
    }
}

#[derive(Default)]
pub struct Records {
    /// Every exec command line, in order, including the inner command of `sudo sh -c`.
    pub commands: Vec<String>,
    /// Every exec command line that ran with a PTY.
    pub pty_commands: Vec<String>,
    /// Lines sudo read from stdin.
    pub sudo_stdin: Vec<String>,
    /// The detach tool (`setsid`, `nohup`, or `sh` for a bare background job) of each
    /// launch, and whether its script ignores SIGHUP itself.
    pub detach_tools: Vec<(String, bool)>,
    /// Commands started as detached jobs, and whether sudo started them.
    pub launched: Vec<(String, bool)>,
    /// Methods that authenticated a user: "password", "keyboard-interactive" or "publickey".
    pub auth_methods: Vec<String>,
    /// Every method a client tried, accepted or not, in order.
    pub auth_attempts: Vec<String>,
    /// Every exec command line exactly as sent, PATH setting included.
    pub raw_commands: Vec<String>,
    /// The line each `sudo sh -c` ran, exactly as sent.
    pub sudo_inner_raw: Vec<String>,
}

pub struct ServerState {
    pub cfg: Mutex<ServerCfg>,
    pub root: tempfile::TempDir,
    pub records: Mutex<Records>,
    pub canned: Mutex<HashMap<String, (String, String, u32)>>,
    pub jobs: Mutex<HashMap<String, Job>>,
    /// Pids of jobs whose process is still running.
    pub alive: Mutex<HashSet<u32>>,
    next_pid: Mutex<u32>,
    sessions: Mutex<Vec<server::Handle>>,
}

pub struct TestServer {
    pub port: u16,
    pub state: Arc<ServerState>,
    accept: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl TestServer {
    pub async fn start(cfg: ServerCfg) -> TestServer {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("tmp")).unwrap();
        let state = Arc::new(ServerState {
            cfg: Mutex::new(cfg),
            root,
            records: Mutex::new(Records::default()),
            canned: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            alive: Mutex::new(HashSet::new()),
            next_pid: Mutex::new(4242),
            sessions: Mutex::new(Vec::new()),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = state.clone();
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let config = Arc::new(server_config(&lock(&st.cfg)));
                let handler = Handler { state: st.clone() };
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, stream, handler).await {
                        let _ = running.await;
                    }
                });
            }
        });
        TestServer {
            port,
            state,
            accept,
        }
    }

    pub fn set_cfg(&self, f: impl FnOnce(&mut ServerCfg)) {
        f(&mut lock(&self.state.cfg));
    }

    pub fn records(&self) -> std::sync::MutexGuard<'_, Records> {
        lock(&self.state.records)
    }

    /// Answers `cmd` with this stdout, stderr and exit status.
    pub fn canned(&self, cmd: &str, stdout: &str, stderr: &str, exit: u32) {
        lock(&self.state.canned).insert(cmd.into(), (stdout.into(), stderr.into(), exit));
    }

    pub fn job(&self, cmd: &str, job: Job) {
        lock(&self.state.jobs).insert(cmd.into(), job);
    }

    /// The real file behind a remote absolute path.
    pub fn path(&self, remote: &str) -> PathBuf {
        local_path(&self.state, remote)
    }

    /// Cuts every live connection from the server side, like a laptop losing Wi-Fi.
    pub async fn drop_connections(&self) {
        let sessions: Vec<_> = lock(&self.state.sessions).drain(..).collect();
        for s in sessions {
            let _ = s
                .disconnect(russh::Disconnect::ByApplication, "gone".into(), "en".into())
                .await;
        }
    }
}

fn server_config(cfg: &ServerCfg) -> server::Config {
    let mut seed = [0u8; 32];
    seed[0] = cfg.host_key_seed;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let mut methods = MethodSet::empty();
    if cfg.offer_publickey || !cfg.authorized_keys.is_empty() {
        methods.push(MethodKind::PublicKey);
    }
    if cfg.kbd_interactive_only {
        methods.push(MethodKind::KeyboardInteractive);
    } else {
        methods.push(MethodKind::Password);
        methods.push(MethodKind::KeyboardInteractive);
    }
    let preferred = if cfg.legacy_only {
        Preferred {
            kex: Cow::Borrowed(&[
                russh::kex::DH_G14_SHA1,
                russh::kex::EXTENSION_SUPPORT_AS_SERVER,
            ]),
            cipher: Cow::Borrowed(&[russh::cipher::AES_128_CBC]),
            mac: Cow::Borrowed(&[russh::mac::HMAC_SHA1]),
            ..Preferred::default()
        }
    } else {
        Preferred::default()
    };
    server::Config {
        keys: vec![key],
        methods,
        preferred,
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        inactivity_timeout: Some(Duration::from_secs(60)),
        max_auth_attempts: cfg
            .max_auth_attempts
            .unwrap_or(server::Config::default().max_auth_attempts),
        ..Default::default()
    }
}

fn local_path(state: &ServerState, remote: &str) -> PathBuf {
    state.root.path().join(remote.trim_start_matches('/'))
}

struct Handler {
    state: Arc<ServerState>,
}

impl server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let cfg = lock(&self.state.cfg).clone();
        lock(&self.state.records)
            .auth_attempts
            .push("password".into());
        if !cfg.kbd_interactive_only && user == cfg.user && password == cfg.password {
            lock(&self.state.records)
                .auth_methods
                .push("password".into());
            return Ok(Auth::Accept);
        }
        Ok(Auth::reject())
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        key: &PublicKey,
    ) -> Result<Auth, Self::Error> {
        let cfg = lock(&self.state.cfg).clone();
        lock(&self.state.records)
            .auth_attempts
            .push("publickey".into());
        if user == cfg.user
            && cfg
                .authorized_keys
                .iter()
                .any(|k| k.key_data() == key.key_data())
        {
            return Ok(Auth::Accept);
        }
        Ok(Auth::reject())
    }

    async fn auth_publickey(&mut self, user: &str, key: &PublicKey) -> Result<Auth, Self::Error> {
        let cfg = lock(&self.state.cfg).clone();
        if user == cfg.user
            && cfg
                .authorized_keys
                .iter()
                .any(|k| k.key_data() == key.key_data())
        {
            lock(&self.state.records)
                .auth_methods
                .push("publickey".into());
            return Ok(Auth::Accept);
        }
        Ok(Auth::reject())
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let cfg = lock(&self.state.cfg).clone();
        let Some(mut response) = response else {
            return Ok(Auth::Partial {
                name: Cow::Borrowed(""),
                instructions: Cow::Borrowed(""),
                prompts: Cow::Owned(vec![(Cow::Borrowed("Password: "), false)]),
            });
        };
        let answer = response.next();
        if user == cfg.user && answer.as_deref() == Some(cfg.password.as_bytes()) {
            lock(&self.state.records)
                .auth_methods
                .push("keyboard-interactive".into());
            return Ok(Auth::Accept);
        }
        Ok(Auth::reject())
    }

    async fn auth_succeeded(&mut self, session: &mut Session) -> Result<(), Self::Error> {
        lock(&self.state.sessions).push(session.handle());
        Ok(())
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        tokio::spawn(run_channel(channel, self.state.clone()));
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        _data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }
}

/// Collects the command and all of stdin, runs it, and sends the result back.
async fn run_channel(mut channel: Channel<Msg>, state: Arc<ServerState>) {
    let mut pty = false;
    let mut cmd = None;
    let mut stdin = Vec::new();
    loop {
        match channel.wait().await {
            Some(ChannelMsg::RequestPty { .. }) => pty = true,
            Some(ChannelMsg::Exec { command, .. }) => {
                let raw = String::from_utf8_lossy(&command).into_owned();
                lock(&state.records).raw_commands.push(raw.clone());
                let c = strip_path(&raw).to_string();
                // A real `cat > dir/file` into a missing dir fails at once, without reading
                // stdin, and the shell exits while the client may still be sending.
                if let Some(dir) = upload_target_dir(&c) {
                    if !local_path(&state, &dir).is_dir() {
                        lock(&state.records).commands.push(c);
                        let msg = format!("sh: can't create {dir}/...: nonexistent directory\n");
                        let _ = channel.extended_data(1, msg.as_bytes()).await;
                        let _ = channel.exit_status(1).await;
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        return;
                    }
                }
                cmd = Some(c)
            }
            Some(ChannelMsg::Data { data }) => stdin.extend_from_slice(&data),
            Some(ChannelMsg::Eof) => break,
            Some(_) => {}
            None => return,
        }
    }
    let Some(cmd) = cmd else { return };
    {
        let mut r = lock(&state.records);
        r.commands.push(cmd.clone());
        if pty {
            r.pty_commands.push(cmd.clone());
        }
    }
    if cmd.starts_with("cat -- ") && lock(&state.cfg).stall_downloads {
        std::future::pending::<()>().await;
    }
    let (mut out, err, code) = run_command(&state, &cmd, &stdin, pty, false);
    // A PTY merges stderr into stdout and turns newlines into CRLF, as a real one does.
    if pty {
        out.extend_from_slice(err.as_bytes());
        out = String::from_utf8_lossy(&out)
            .replace('\n', "\r\n")
            .into_bytes();
    } else if !err.is_empty() {
        let _ = channel.extended_data(1, err.as_bytes()).await;
    }
    if !out.is_empty() {
        let _ = channel.data(&out[..]).await;
    }
    let _ = channel.exit_status(code).await;
    let _ = channel.eof().await;
    let _ = channel.close().await;
}

/// Splits a command line into words, honouring single quotes and backslash escapes outside
/// them. Operators must be separated by spaces, which is how the transport writes them.
fn words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = cmd.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' | '\n' => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    out
}

const HUP_TRAP: &str = "trap '' HUP\n";
const JOB_PREFIX: &str = "echo HELIX-STARTED $$\n(\n";
const JOB_SUFFIX: &str = "\n)\nprintf '\\nHELIX-EXIT %s\\n' \"$?\"";

/// The directory an upload command writes its `.part` into.
fn upload_target_dir(cmd: &str) -> Option<String> {
    let w = words(cmd);
    if w.first().map(String::as_str) != Some("cat") || w.get(1).map(String::as_str) != Some(">") {
        return None;
    }
    let part = w.get(2)?;
    Some(
        part.rsplit_once('/')
            .map(|(d, _)| d)
            .unwrap_or("")
            .to_string(),
    )
}

/// The command without the PATH setting the transport puts in front of it.
fn strip_path(cmd: &str) -> &str {
    cmd.strip_prefix(SBIN_PATH).unwrap_or(cmd)
}

fn run_command(
    state: &Arc<ServerState>,
    cmd: &str,
    stdin: &[u8],
    pty: bool,
    as_root: bool,
) -> (Vec<u8>, String, u32) {
    let cmd = strip_path(cmd);
    if let Some((o, e, c)) = lock(&state.canned).get(cmd).cloned() {
        return (o.into_bytes(), e, c);
    }
    let cfg = lock(&state.cfg).clone();
    let w = words(cmd);
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["command", "-v", tool] if *tool == "setsid" || *tool == "nohup" => {
            let present = if *tool == "setsid" {
                cfg.has_setsid
            } else {
                cfg.has_nohup
            };
            if present {
                (format!("/usr/bin/{tool}\n").into_bytes(), String::new(), 0)
            } else {
                (Vec::new(), String::new(), 1)
            }
        }
        ["kill", "-0", pid, "2>/dev/null", "||", "[", "-d", proc_dir, "]"]
            if *proc_dir == format!("/proc/{pid}") =>
        {
            let alive = pid
                .parse::<u32>()
                .is_ok_and(|p| lock(&state.alive).contains(&p));
            (Vec::new(), String::new(), if alive { 0 } else { 1 })
        }
        ["cat", ">", part, "&&", "mv", part2, dest, "||", "{", "rm", "-f", part3, ";", "false", ";", "}"]
            if part == part2 && part == part3 =>
        {
            upload(state, &cfg, part, dest, stdin, true)
        }
        ["cat", ">", part, "&&", "mv", part2, dest] if part == part2 => {
            upload(state, &cfg, part, dest, stdin, false)
        }
        ["cat", "--", path] => match std::fs::read(local_path(state, path)) {
            Ok(bytes) => (bytes, String::new(), 0),
            Err(_) => (
                Vec::new(),
                format!("cat: can't open '{path}': No such file or directory\n"),
                1,
            ),
        },
        ["rm", "-f", path] => {
            let _ = std::fs::remove_file(local_path(state, path));
            (Vec::new(), String::new(), 0)
        }
        ["wc", "-c", "<", path] => match std::fs::metadata(local_path(state, path)) {
            Ok(m) => (format!("{}\n", m.len()).into_bytes(), String::new(), 0),
            Err(_) => (
                Vec::new(),
                format!("sh: can't open {path}: no such file\n"),
                1,
            ),
        },
        ["tail", "-c", from, path] if from.starts_with('+') => {
            let Ok(start) = from[1..].parse::<usize>() else {
                return (Vec::new(), "tail: invalid number\n".into(), 1);
            };
            match std::fs::read(local_path(state, path)) {
                Ok(bytes) => {
                    let s = start.saturating_sub(1).min(bytes.len());
                    (bytes[s..].to_vec(), String::new(), 0)
                }
                Err(_) => (
                    Vec::new(),
                    format!("tail: can't open '{path}': No such file or directory\n"),
                    1,
                ),
            }
        }
        ["sudo", "-S", "-p", "", "sh", "-c", inner] => {
            if cfg.sudo_requiretty && !pty {
                return (
                    Vec::new(),
                    "sudo: sorry, you must have a tty to run sudo\n".into(),
                    1,
                );
            }
            let text = String::from_utf8_lossy(stdin);
            let line = text.lines().next().unwrap_or("").trim_end_matches('\r');
            lock(&state.records).sudo_stdin.push(line.to_string());
            if line != cfg.sudo_password {
                return (
                    Vec::new(),
                    "Sorry, try again.\nsudo: 1 incorrect password attempt\n".into(),
                    1,
                );
            }
            {
                let mut r = lock(&state.records);
                r.sudo_inner_raw.push(inner.to_string());
                r.commands.push(strip_path(inner).to_string());
            }
            run_command(state, inner, b"", pty, true)
        }
        [tool, "sh", "-c", script, ">", log, "2>&1", "<", "/dev/null", "&"]
            if *tool == "setsid" || *tool == "nohup" =>
        {
            let present = if *tool == "setsid" {
                cfg.has_setsid
            } else {
                cfg.has_nohup
            };
            if !present {
                return (Vec::new(), format!("sh: {tool}: not found\n"), 127);
            }
            launch(state, &cfg, tool, script, log, as_root)
        }
        ["sh", "-c", script, ">", log, "2>&1", "<", "/dev/null", "&"] => {
            launch(state, &cfg, "sh", script, log, as_root)
        }
        _ => (Vec::new(), format!("sh: {cmd}: not found\n"), 127),
    }
}

/// `cat > part && mv part dest`, with `cleanup` the `|| { rm -f part; false; }` tail.
fn upload(
    state: &Arc<ServerState>,
    cfg: &ServerCfg,
    part: &str,
    dest: &str,
    stdin: &[u8],
    cleanup: bool,
) -> (Vec<u8>, String, u32) {
    let mut bytes = stdin.to_vec();
    if cfg.truncate_uploads {
        bytes.pop();
    }
    let part_path = local_path(state, part);
    if let Err(e) = std::fs::write(&part_path, &bytes) {
        return (Vec::new(), format!("sh: can't create {part}: {e}\n"), 1);
    }
    let moved = if cfg.fail_mv {
        Err("mv: cannot move".to_string())
    } else {
        std::fs::rename(&part_path, local_path(state, dest)).map_err(|e| format!("mv: {e}"))
    };
    match moved {
        Ok(()) => (Vec::new(), String::new(), 0),
        Err(e) => {
            if cleanup {
                let _ = std::fs::remove_file(&part_path);
            }
            (Vec::new(), format!("{e}\n"), 1)
        }
    }
}

fn launch(
    state: &Arc<ServerState>,
    cfg: &ServerCfg,
    tool: &str,
    script: &str,
    log: &str,
    as_root: bool,
) -> (Vec<u8>, String, u32) {
    let (hup_trap, rest) = match script.strip_prefix(HUP_TRAP) {
        Some(rest) => (true, rest),
        None => (false, script),
    };
    let Some(job_cmd) = rest
        .strip_prefix(JOB_PREFIX)
        .and_then(|s| s.strip_suffix(JOB_SUFFIX))
    else {
        return (Vec::new(), "unrecognised job script\n".into(), 2);
    };
    {
        let mut r = lock(&state.records);
        r.detach_tools.push((tool.to_string(), hup_trap));
        r.launched.push((job_cmd.to_string(), as_root));
    }
    let log_path = local_path(state, log);
    if let Some(left) = &cfg.broken_launch {
        if !left.is_empty() {
            let _ = std::fs::write(&log_path, left);
        }
        return (Vec::new(), String::new(), 0);
    }
    if let Err(e) = std::fs::write(&log_path, b"") {
        return (Vec::new(), format!("sh: can't create {log}: {e}\n"), 1);
    }
    let job = lock(&state.jobs).get(job_cmd).cloned().unwrap_or(Job {
        steps: vec![JobStep::Write(format!("sh: {job_cmd}: not found\n"))],
        exit: 127,
    });
    let pid = {
        let mut next = lock(&state.next_pid);
        *next += 1;
        *next - 1
    };
    lock(&state.alive).insert(pid);
    tokio::spawn(run_job(state.clone(), log_path, job, pid));
    (Vec::new(), String::new(), 0)
}

async fn run_job(state: Arc<ServerState>, log: PathBuf, job: Job, pid: u32) {
    use std::io::Write;
    let append = |b: &[u8]| {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&log) {
            let _ = f.write_all(b);
        }
    };
    append(format!("HELIX-STARTED {pid}\n").as_bytes());
    for step in job.steps {
        match step {
            JobStep::Write(s) => append(s.as_bytes()),
            JobStep::Bytes(b) => append(&b),
            JobStep::Wait(n) => n.notified().await,
            JobStep::Die => {
                lock(&state.alive).remove(&pid);
                return;
            }
        }
    }
    append(format!("\nHELIX-EXIT {}\n", job.exit).as_bytes());
    lock(&state.alive).remove(&pid);
}
