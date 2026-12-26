// SPDX-License-Identifier: GPL-3.0-or-later
// Drives the built app through one run on a real printer, over WebDriver (tauri-driver on
// E2E_DRIVER, default http://127.0.0.1:4444): an install or update, a removal, or a restore from
// a backup. It stops at the first screen it does not know how to answer safely, so it confirms
// only what E2E_CONFIRM and E2E_ACTIONS name.
//
//   E2E_APP      the app binary (target/debug/helix_installer_app)
//   E2E_HOST     the printer's address, found by discovery or typed in by hand
//   E2E_TASK     install (default: the card's Install or Update button), remove, restore_backup,
//                backup (Back up this printer), or look: print the printer's card and press nothing
//   E2E_MODEL    the start of the model's name to pick when typing the address in (default
//                "Klipper host")
//   E2E_MODEL_ID the model to answer "Which model is this?" or "Which printer is this?" with
//                (the button's text)
//   E2E_USER     the SSH user name
//   E2E_KEY      1: sign in with the SSH key instead of a password
//   E2E_PW_VAR   the name of the environment variable holding the password; its value is typed
//                into the password fields and never printed. Needed unless E2E_KEY is 1
//   E2E_BACKUP   computer (default) or printer: where the backup screen keeps the copy. There is
//                no way to skip the backup from here
//   E2E_BACKUP_SCOPE  all (default) or database_and_config
//   E2E_PICK     text in the backup to restore (default: the first one listed, the newest)
//   E2E_ANSWERS  JSON [[question text, answer text], ...] for the screens that ask a question
//   E2E_CONFIRM  JSON [text, ...]: a confirm screen whose text holds one of these is accepted
//   E2E_ACTIONS  JSON [text, ...]: an "On your printer" screen whose text holds one of these is
//                answered "I've done this"
//   E2E_NETWORK  a network to search when discovery does not list E2E_HOST (192.168.30.0/24)
//   E2E_STOP_AT  a regular expression: the first progress screen whose heading matches gets its
//                Stop button pressed. The run then ends with "... stopped", exit code 2
//   E2E_RESUME   1: continue the unfinished run the banner lists first instead of starting from
//                a card, and answer its "part-way" screen with Try this step again, once
//   E2E_SHOTS    the directory screenshots go to, as NN-<screen>.png
//   E2E_KEPT_WAIT  look and delete_kept: how long (ms, default 15000) to wait for the card's
//                "Backups kept on this printer" list; a card without one is printed as it is
//   E2E_KEPT_PICK  delete_kept: text in the kept backup's line to delete (default: the first)
//   E2E_BUNDLE   a file to write the finished run's support report to (export_bundle, unmasked),
//                taken before Finish while the app still holds the run and the printer's output
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const DRIVER = process.env.E2E_DRIVER ?? "http://127.0.0.1:4444";
const APP = need("E2E_APP");
const HOST = need("E2E_HOST");
const MODEL = process.env.E2E_MODEL ?? "Klipper host";
const USER = need("E2E_USER");
const USE_KEY = process.env.E2E_KEY === "1";
const PASSWORD = process.env.E2E_PW_VAR ? process.env[process.env.E2E_PW_VAR] : "";
const SHOTS = need("E2E_SHOTS");
const TASK = process.env.E2E_TASK ?? "install";
const MODEL_ID = process.env.E2E_MODEL_ID ?? "";
const BACKUP = process.env.E2E_BACKUP ?? "computer";
const SCOPE = process.env.E2E_BACKUP_SCOPE ?? "all";
const PICK = process.env.E2E_PICK ?? "";
const ANSWERS = JSON.parse(process.env.E2E_ANSWERS ?? "[]");
const CONFIRM = JSON.parse(process.env.E2E_CONFIRM ?? "[]");
const ACTIONS = JSON.parse(process.env.E2E_ACTIONS ?? "[]");
const STOP_AT = process.env.E2E_STOP_AT ? new RegExp(process.env.E2E_STOP_AT) : null;
const RESUME = process.env.E2E_RESUME === "1";
const NETWORK = process.env.E2E_NETWORK ?? "";
const ELEMENT = "element-6066-11e4-a52e-4f735466cecf";

if (!USE_KEY && !PASSWORD) fail("no password: set E2E_PW_VAR, or E2E_KEY=1");
if (!["install", "remove", "restore_backup", "backup", "look", "delete_kept"].includes(TASK)) fail(`unknown E2E_TASK ${TASK}`);
if (!["computer", "printer"].includes(BACKUP)) fail(`unknown E2E_BACKUP ${BACKUP}`);
if (!["all", "database_and_config"].includes(SCOPE)) fail(`unknown E2E_BACKUP_SCOPE ${SCOPE}`);
mkdirSync(SHOTS, { recursive: true });

function need(name) {
  const v = process.env[name];
  if (!v) fail(`${name} is not set`);
  return v;
}

function fail(msg) {
  console.error(`${stamp()} FAIL ${msg}`);
  process.exit(1);
}

function stamp() {
  return new Date().toISOString();
}

function log(msg) {
  console.log(`${stamp()} ${msg}`);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function wd(method, path, body) {
  const res = await fetch(`${DRIVER}${path}`, {
    method,
    headers: { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = await res.json();
  if (!res.ok) throw new Error(`${method} ${path}: ${JSON.stringify(json.value)}`);
  return json.value;
}

let session = null;
const s = (path) => `/session/${session}${path}`;

async function exec(script, ...args) {
  return wd("POST", s("/execute/sync"), { script, args });
}

async function find(xpath) {
  const found = await wd("POST", s("/elements"), { using: "xpath", value: xpath });
  return found.map((e) => e[ELEMENT]);
}

async function click(id) {
  try {
    await wd("POST", s(`/element/${id}/click`), {});
  } catch (e) {
    // A sticky action bar can cover a control lower on a long screen.
    if (!String(e).includes("click intercepted")) throw e;
    await exec("arguments[0].scrollIntoView({ block: 'center' }); arguments[0].click();", { [ELEMENT]: id });
  }
}

async function type(id, text) {
  await wd("POST", s(`/element/${id}/clear`), {});
  await wd("POST", s(`/element/${id}/value`), { text });
}

let shotNo = 0;
async function shot(name) {
  shotNo += 1;
  const file = join(SHOTS, `${String(shotNo).padStart(2, "0")}-${name}.png`);
  writeFileSync(file, Buffer.from(await wd("GET", s("/screenshot")), "base64"));
  log(`screenshot ${file}`);
}

/** The main area's text, one line per block, for telling screens apart and for the log. */
async function mainText() {
  return exec("const m = document.querySelector('main'); return m ? m.innerText : '';");
}

/** The run screen's text and its heading, or null while the picker is still showing. */
async function runScreen() {
  return exec(
    "const r = document.querySelector('main .run'); if (!r) return null;" +
      "const h = r.querySelector('h1'); return { text: r.innerText, heading: h ? h.innerText.trim() : '' };",
  );
}

async function waitFor(what, test, timeoutMs) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    const text = await mainText();
    if (test(text)) return text;
    if (Date.now() > end) fail(`timed out waiting for ${what}; the screen shows:\n${text}`);
    await sleep(500);
  }
}

function slug(text) {
  const first = text.split("\n").find((l) => l.trim()) ?? "blank";
  return first.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 40) || "blank";
}

/** Searches E2E_NETWORK from the manual screen; the picker lists what answered. */
async function searchNetwork() {
  log(`searching ${NETWORK}`);
  await click((await find("//button[contains(.,\"My printer isn't listed\")]"))[0]);
  await waitFor("the manual screen", (t) => t.includes("Find your printer"), 5_000);
  await type((await find("//label[span='Network to search']/input"))[0], NETWORK);
  await click((await find("//button[normalize-space(.)='Search this network']"))[0]);
}

const SEARCH_DONE = (t) => t.includes("Choose your printer") && !t.includes("Looking for printers");
/** How long, and how often, a run on a known printer searches again while it is rebooting. */
const BACK_WAIT_MS = 90_000;
const BACK_POLL_MS = 3_000;

/** Searches again every few seconds until `HOST` is listed, for a printer that is still booting. */
async function waitForPrinterBack(text) {
  const end = Date.now() + BACK_WAIT_MS;
  while (!text.includes(HOST) && Date.now() < end) {
    log(`discovery did not list ${HOST}; waiting for your printer to come back`);
    await sleep(BACK_POLL_MS);
    const again = await find("//button[normalize-space(.)='Search again']");
    if (again.length !== 1) break;
    await click(again[0]);
    text = await waitFor("the printer search to finish", SEARCH_DONE, 90_000);
  }
  return text;
}

async function pickPrinter() {
  let text = await waitFor("the printer search to finish", SEARCH_DONE, 90_000);
  if (TASK !== "install" && !NETWORK) text = await waitForPrinterBack(text);
  if (!text.includes(HOST) && NETWORK) {
    await searchNetwork();
    text = await waitFor(
      "the network search",
      (t) => t.includes("Choose your printer") && !t.includes("Looking for printers"),
      180_000,
    );
  }
  return startFrom(text);
}

/** Deletes one kept backup from the card: Delete, then the confirm's "Delete it". */
async function deleteKept(card, kept) {
  const pick = process.env.E2E_KEPT_PICK ?? "";
  const rows = await find(`${kept}//li${pick ? `[contains(.,${JSON.stringify(pick)})]` : ""}`);
  if (rows.length === 0) fail(`no kept backup${pick ? ` with ${pick}` : ""} on the card`);
  const del = await find(`(${kept}//li${pick ? `[contains(.,${JSON.stringify(pick)})]` : ""})[1]//button[normalize-space(.)='Delete']`);
  if (del.length !== 1) fail("the kept backup has no Delete button");
  await click(del[0]);
  const ask = await find(`${kept}//div[contains(@class,'kept-ask')]`);
  if (ask.length !== 1) fail("Delete asked nothing");
  const q = await exec("return arguments[0].innerText;", { [ELEMENT]: ask[0] });
  log(`the delete confirm:\n${q.replace(/^/gm, "  | ")}`);
  await shot("kept-ask");
  await click((await find(`${kept}//button[normalize-space(.)='Delete it']`))[0]);
  const end = Date.now() + 60_000;
  while (Date.now() < end) {
    await sleep(500);
    if ((await find(`${kept}//div[contains(@class,'kept-ask')]`)).length === 0) break;
    const err = await find(`${card}//p[contains(@class,'field-error')]`);
    if (err.length) fail(`the delete failed: ${await exec("return arguments[0].innerText;", { [ELEMENT]: err[0] })}`);
  }
  const after = await exec("return arguments[0].innerText;", { [ELEMENT]: (await find(card))[0] });
  log(`the card after the delete:\n${after.replace(/^/gm, "  | ")}`);
  await shot("card-after-delete");
  return "looked";
}

async function startFrom(text) {
  if (text.includes(HOST)) {
    await shot("picker-found");
    // The cards below the fold, so every printer found is on a screenshot.
    await exec("document.querySelector('li.candidate:last-of-type')?.scrollIntoView({ block: 'end' });");
    await shot("picker-found-rest");
    await exec("window.scrollTo(0, 0);");
    const card = `//li[contains(@class,'candidate')][.//*[contains(text(),'${HOST}')]]`;
    const cards = await find(card);
    if (cards.length !== 1) fail(`expected one card for ${HOST}, found ${cards.length}`);
    if (TASK === "look" || TASK === "delete_kept") {
      const kept = `${card}//div[contains(@class,'kept')]`;
      const until = Date.now() + Number(process.env.E2E_KEPT_WAIT ?? 15_000);
      while ((await find(kept)).length === 0 && Date.now() < until) await sleep(250);
      const said = await exec("return arguments[0].innerText;", { [ELEMENT]: cards[0] });
      log(`the card for ${HOST}:\n${said.replace(/^/gm, "  | ")}`);
      await shot("card");
      if (TASK === "look") return "looked";
      return deleteKept(card, kept);
    }
    const label = {
      install: "contains(@class,'primary')",
      remove: "@data-task='remove'",
      restore_backup: "normalize-space(.)='Restore from a backup'",
      backup: "normalize-space(.)='Back up this printer'",
    }[TASK];
    let buttons = await find(`${card}//div[contains(@class,'go')]//button[${label}]`);
    if (buttons.length === 0 && TASK === "install" && MODEL_ID) {
      buttons = await find(`${card}//div[contains(@class,'choices')]//button[normalize-space(.)='${MODEL_ID}']`);
    }
    if (buttons.length !== 1) fail(`the card for ${HOST} has no button for ${TASK}:\n${text}`);
    log(`discovery found ${HOST}; starting ${TASK} from its card`);
    await click(buttons[0]);
    return;
  }
  await shot("picker-not-found");
  if (TASK !== "install") fail(`discovery did not list ${HOST}, and only an install starts from a typed address`);
  log(`discovery did not list ${HOST}; typing it in`);
  await click((await find("//button[contains(.,\"My printer isn't listed\")]"))[0]);
  await waitFor("the manual screen", (t) => t.includes("Find your printer"), 5_000);
  const model = await find(`//button[@role='radio'][.//span[starts-with(normalize-space(.),'${MODEL}')]]`);
  if (model.length === 0) fail(`no model button for ${MODEL}`);
  await click(model[0]);
  await type((await find("//input[@placeholder='192.168.1.50']"))[0], HOST);
  await shot("manual");
  await click((await find("//main//button[contains(@class,'primary')]"))[0]);
}

async function signIn() {
  // The screen's text can outlive its form for a moment while the app signs in.
  const user = await find("//label[span='User name']/input");
  if (user.length === 0) return sleep(250);
  await type(user[0], USER);
  if (USE_KEY) {
    const box = await find("//label[contains(.,'Use my SSH key')]/input");
    if (box.length !== 1) fail("the sign-in screen offers no SSH key");
    if (!(await exec("return arguments[0].checked;", { [ELEMENT]: box[0] }))) await click(box[0]);
    await shot("login");
    const phrase = await find("//label[span='Key passphrase']/input");
    if (phrase.length) await type(phrase[0], "");
    const submit = await find("//button[@type='submit']");
    if (submit.length === 0) return;
    log(`signing in as ${USER} with the SSH key`);
    await click(submit[0]);
    return;
  }
  await shot("login");
  await type((await find("//label[span='Password']/input"))[0], PASSWORD);
  log(`signing in as ${USER}`);
  await click((await find("//button[@type='submit']"))[0]);
}

async function sudo() {
  await shot("sudo");
  if (!PASSWORD) fail("the printer asks for the sudo password and E2E_PW_VAR is not set");
  await type((await find("//form//input[@type='password' or @type='text']"))[0], PASSWORD);
  log("giving the sudo password");
  await click((await find("//button[@type='submit']"))[0]);
}

/** The first entry of a JSON list of [text, value] pairs (or plain texts) the screen holds. */
function matching(list, text) {
  return list.find((e) => text.includes(Array.isArray(e) ? e[0] : e));
}

async function backup(text) {
  if (!text.includes("Where to keep it")) fail(`a backup screen without targets:\n${text}`);
  const radio = await find(`//input[@name='target'][@value='${BACKUP}']`);
  if (radio.length !== 1) fail(`the backup screen offers no ${BACKUP} target:\n${text}`);
  // A WebDriver click lands on whatever covers the radio's centre at that moment.
  await exec("arguments[0].scrollIntoView({ block: 'center' }); arguments[0].click();", { [ELEMENT]: radio[0] });
  await sleep(300);
  const only = await find("//label[contains(.,'Only print history, settings and config')]/input");
  if (only.length) {
    const checked = await exec("return arguments[0].checked;", { [ELEMENT]: only[0] });
    if (checked !== (SCOPE === "database_and_config")) await click(only[0]);
  } else if (SCOPE === "database_and_config") {
    log("the backup screen offers no smaller scope; it keeps everything it lists");
  }
  const skip = await exec("const s = document.querySelector('label.skip input'); return s ? s.checked : false;");
  if (skip) fail("the backup screen has Continue without a backup ticked");
  await shot("backup");
  const go = await find("//form//button[@type='submit'][normalize-space(.)='Back up']");
  if (go.length !== 1) {
    const state = await exec(
      "return [...document.querySelectorAll('form input')].map((r) => r.name + ':' + r.value + '=' + r.checked).join(' ') + ' | ' + document.querySelector('form button[type=submit]')?.outerHTML;",
    );
    fail(`the Back up button is missing (${state}):\n${await mainText()}`);
  }
  let enabled = false;
  for (let i = 0; !enabled && i < 20; i++) {
    enabled = await exec("return !arguments[0].disabled;", { [ELEMENT]: go[0] });
    if (!enabled) await sleep(250);
  }
  if (!enabled) {
    const state = await exec(
      "return [...document.querySelectorAll('input[name=target]')].map((r) => r.value + '=' + r.checked).join(' ') + ' | ' + document.querySelector('form button[type=submit]').outerHTML;",
    );
    fail(`the Back up button is disabled (${state}):\n${await mainText()}`);
  }
  log(`backing up to the ${BACKUP}, ${SCOPE}`);
  await click(go[0]);
  // The form stays up, its button disabled, until the engine answers the choice.
  for (let i = 0; i < 1200; i++) {
    if ((await find("//form//button[@type='submit'][normalize-space(.)='Back up']")).length === 0) return;
    await sleep(500);
  }
  fail("the backup screen did not move on in 10 minutes");
}

async function chooseBackup(text) {
  const buttons = await find("//div[contains(@class,'answers')]//button[contains(@class,'answer')]");
  if (buttons.length === 0) fail(`no backups listed:\n${text}`);
  let pick = buttons[0];
  if (PICK) {
    const hit = await find(
      `//div[contains(@class,'answers')]//button[contains(@class,'answer')][contains(.,${JSON.stringify(PICK)})]`,
    );
    if (hit.length !== 1) fail(`expected one backup holding "${PICK}", found ${hit.length}:\n${text}`);
    pick = hit[0];
  }
  await shot("choose-backup");
  log(`restoring: ${(await exec("return arguments[0].innerText;", { [ELEMENT]: pick })).replace(/\n/g, " / ")}`);
  await click(pick);
}

async function answer(heading, text) {
  const pair = matching(ANSWERS, heading) ?? (MODEL_ID && /Which (model|printer) is this/.test(heading) ? [heading, MODEL_ID] : null);
  if (!pair) {
    await shot(`stopped-at-${slug(heading)}`);
    fail(`a question this script has no answer for:\n${text}`);
  }
  const b = await find(`//div[contains(@class,'answers')]//button[contains(normalize-space(.),${JSON.stringify(pair[1])})]`);
  if (b.length !== 1) fail(`expected one answer "${pair[1]}" to "${heading}", found ${b.length}:\n${text}`);
  await shot(`ask-${slug(heading)}`);
  log(`answering "${heading}" with "${pair[1]}"`);
  await click(b[0]);
}

async function pressPrimary(name, text) {
  const b = await find("//main//div[contains(@class,'actions')]//button[contains(@class,'primary')]");
  if (b.length !== 1) fail(`no single primary button on the ${name} screen:\n${text}`);
  await shot(`${name}-${slug(text)}`);
  log(`pressing ${await exec("return arguments[0].innerText;", { [ELEMENT]: b[0] })}`);
  await click(b[0]);
}

let done = false;

/** Which kind of prompt the run screen shows, from the buttons it carries. */
async function promptKind() {
  return exec(`
    const r = document.querySelector('main .run');
    if (!r) return null;
    if (r.querySelector('.eyebrow')?.innerText.trim() === 'On your printer') return 'user_action';
    if (r.querySelector('.answers')) return 'ask';
    const p = r.querySelector('.actions button.primary');
    if (!p) return null;
    const t = p.innerText.trim();
    if (t === 'Next') return 'info';
    if (r.querySelector('form')) return 'form';
    if (r.querySelector('.bar')) return null;
    return 'confirm';`);
}

/** Presses Finish on the done screen, so the run closes the way a user closes it. */
async function finish() {
  done = true;
  const b = await find("//main//section[contains(@class,'done')]//button[normalize-space(.)='Finish']");
  if (b.length === 1) await click(b[0]);
}

/** Writes the newest run's support report, as the Recovery screen's export gives it, to `path`. */
async function saveBundle(path) {
  const dir = `${need("XDG_DATA_HOME")}/org.helixscreen.installer/logs`;
  const newest = readdirSync(dir).filter((f) => f.endsWith(".log")).sort().pop();
  const ids = [...readFileSync(`${dir}/${newest}`, "utf8").matchAll(/(run-\d+-\d+): started/g)];
  if (ids.length === 0) fail(`no run started in ${newest}`);
  const runId = ids[ids.length - 1][1];
  const report = await wd("POST", s("/execute/async"), {
    script:
      "const done = arguments[arguments.length - 1];" +
      "window.__TAURI_INTERNALS__.invoke('export_bundle', { runId: arguments[0], mask: false })" +
      ".then((r) => done({ ok: r }), (e) => done({ err: JSON.stringify(e) }));",
    args: [runId],
  });
  if (report.err) fail(`export_bundle ${runId}: ${report.err}`);
  writeFileSync(path, report.ok);
  log(`support report for ${runId} written to ${path} (${report.ok.length} bytes)`);
}

async function main() {
  const created = await wd("POST", "/session", {
    capabilities: { alwaysMatch: { "tauri:options": { application: APP } } },
  });
  session = created.sessionId;
  log(`session ${session}`);
  let outcome = "unknown";
  done = false;
  try {
    await waitFor("the printer list", (t) => !t.includes("Loading the list of printers"), 30_000);
    const first = await mainText();
    if (first.includes("Can't load the printer list")) {
      await shot("no-list");
      fail(`the printer list did not load:\n${first}`);
    }
    await shot("picker-searching");
    if (RESUME) {
      const xp = "//aside[contains(@class,'banner')]//button[starts-with(normalize-space(.),'Continue the ')]";
      let go = [];
      for (let i = 0; go.length === 0 && i < 60; i++) {
        go = await find(xp);
        if (go.length === 0) await sleep(500);
      }
      if (go.length === 0) fail("no unfinished run to continue");
      log("continuing the unfinished run");
      await click(go[0]);
    } else if ((await pickPrinter()) === "looked") {
      done = true;
      log("outcome: looked at the card");
      return;
    }
    for (let i = 0; !(await runScreen()); i++) {
      if (i > 120) fail(`the run screen never opened; the screen shows:\n${await mainText()}`);
      await sleep(250);
    }

    let last = "";
    let retried = false;
    let stopped = false;
    const end = Date.now() + Number(process.env.E2E_TIMEOUT_MIN ?? 40) * 60_000;
    while (Date.now() < end) {
      const screen = await runScreen();
      if (!screen) fail(`the run screen closed; the screen shows:\n${await mainText()}`);
      const { text, heading } = screen;
      if (STOP_AT && !stopped && STOP_AT.test(heading)) {
        const button = await find("//main//button[starts-with(normalize-space(.),'Stop the ')]");
        if (button.length > 0) {
          stopped = true;
          log(`pressing Stop during "${heading}"`);
          await shot(`stop-${slug(heading)}`);
          await click(button[0]);
          continue;
        }
      }
      const steady = text.replace(/\d+:\d\d so far|[\d.]+ [KMG]?B of [\d.]+ [KMG]?B/g, "");
      if (steady !== last && text.trim()) {
        last = steady;
        log(`screen:\n${text.replace(/^/gm, "  | ")}`);
        if (await find("//main//section[contains(@class,'done')]").then((d) => d.length > 0)) {
          await shot(`done-${slug(heading)}`);
          outcome = heading;
          if (process.env.E2E_BUNDLE) await saveBundle(process.env.E2E_BUNDLE);
          await finish();
          break;
        }
        if (RESUME && !retried && /part-way through/.test(heading)) {
          retried = true;
          await shot(`resume-${slug(heading)}`);
          log("trying the step again");
          await click((await find("//main//button[normalize-space(.)='Try this step again']"))[0]);
          await sleep(250);
          continue;
        }
        if (/stopped$|didn't start$|can't be set up automatically|part-way through/.test(heading)) {
          await shot(slug(heading));
          outcome = heading;
          break;
        }
        const prompt = await promptKind();
        if (heading === "Sign in to your printer") {
          if (text.includes("didn't accept")) {
            await shot("login-refused");
            fail("the printer refused the login");
          }
          await signIn();
        } else if (heading === "Your printer needs your password") {
          if (text.includes("didn't accept")) fail("the printer refused the sudo password");
          await sudo();
        } else if (heading === "Back up your printer first" || heading === "Back up your printer") {
          await backup(text);
        } else if (heading === "Which backup should go back on the printer?") {
          await chooseBackup(text);
        } else if (prompt === "info") {
          await pressPrimary("info", text);
        } else if (prompt === "user_action") {
          if (!matching(ACTIONS, text)) {
            await shot(`stopped-at-${slug(text)}`);
            fail(`an "On your printer" step not listed in E2E_ACTIONS:\n${text}`);
          }
          await pressPrimary("action", text);
        } else if (prompt === "confirm") {
          if (!matching(CONFIRM, text)) {
            await shot(`stopped-at-${slug(text)}`);
            fail(`a confirm not listed in E2E_CONFIRM:\n${text}`);
          }
          await pressPrimary("confirm", text);
        } else if (prompt === "ask") {
          await answer(heading, text);
        } else if (/\d+:\d\d so far/.test(text)) {
          await shot(`running-${slug(text)}`);
        } else if (/Getting (the install )?ready|\nWaiting \d/.test(text)) {
          await shot("getting-ready");
        } else if (await find("//section//div[contains(@class,'bar')]").then((b) => b.length > 0)) {
          await shot(`progress-${slug(heading)}`);
        } else {
          await shot(`stopped-at-${slug(text)}`);
          fail(`a screen this script does not answer:\n${text}`);
        }
      }
      await sleep(250);
    }
    log(`outcome: ${outcome}`);
    if (!done) process.exitCode = 2;
  } finally {
    await wd("DELETE", s("")).catch(() => {});
  }
}

main().catch((e) => fail(e.stack ?? String(e)));
