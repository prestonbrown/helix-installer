// SPDX-License-Identifier: GPL-3.0-or-later
// node windows.mjs guard|real EXE NAME   the same checks as mac.sh, driven over WebView2's
// debugging port. Screenshots of the whole desktop go to out/.
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const { chromium } = createRequire(join(here, "../../ui/package.json"))("playwright");
const [mode, exe, name = mode] = process.argv.slice(2);
mkdirSync("out", { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const ps = (script) => execFileSync("powershell", ["-NoProfile", "-Command", script], { encoding: "utf8" });
let bad = false;
const check = (what, ok) => {
  console.log(`${ok ? "PASS" : "FAIL"} ${what}`);
  if (!ok) bad = true;
};
const shot = (n) =>
  ps(`Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds;
$i=New-Object System.Drawing.Bitmap $b.Width,$b.Height; [System.Drawing.Graphics]::FromImage($i).CopyFromScreen(0,0,0,0,$i.Size);
$i.Save("$pwd\\out\\${name}-${n}.png")`);

const lists = join(here, "list");
const env = { ...process.env, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: "--remote-debugging-port=9222" };
let fake;
if (mode === "guard") {
  fake = spawn("python", [join(here, "fake_printer.py")], { stdio: "inherit" });
  env.HELIX_INSTALLER_MANIFEST = join(lists, "manifest.json");
  env.HELIX_INSTALLER_PUBKEY = join(lists, "dev.pub");
  env.HELIX_INSTALLER_PQ_PUBKEY = join(lists, "dev-pq.pub");
}
const app = spawn(exe, [], { env, stdio: "inherit" });
let ended = false;
app.on("exit", (code) => {
  ended = true;
  console.log(`the app ended, code ${code}`);
});
let browser;
for (let i = 0; !browser && i < 60; i++) {
  await sleep(1000);
  browser = await chromium.connectOverCDP("http://127.0.0.1:9222").catch(() => null);
}
check("opens", !ended);
if (!browser) {
  bad = true;
  shot("no-debug-port");
  console.log(ps(`Get-Process -Id ${app.pid} -ErrorAction SilentlyContinue | Format-List Id,MainWindowTitle,Responding
Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Select-Object -First 1 -ExpandProperty CommandLine
Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object LocalPort -in 9222,7125 | Format-Table LocalAddress,LocalPort`));
}
if (browser) {
  const page = browser.contexts()[0].pages()[0];
  await sleep(10_000);
  shot("open");
  console.log(await page.innerText("body"));
  const close = () => ps(`(Get-Process -Id ${app.pid}).CloseMainWindow()`);
  if (mode === "guard") {
    await page.getByText("isn't listed").click();
    await page.locator("#by-address input").fill("127.0.0.1");
    await page.keyboard.press("Enter");
    await page.getByRole("button", { name: "Install HelixScreen" }).click({ timeout: 60_000 });
    await page.locator(".notice").waitFor({ timeout: 30_000 });
    shot("under-way");
    close();
    await sleep(2000);
    shot("close-asked");
    check("closing asks first", !ended && (await page.getByText("isn't finished").isVisible()));
    await page.getByRole("button", { name: "Keep it open" }).click();
    await sleep(1000);
    check("Keep it open keeps it", !ended);
    close();
    await sleep(1500);
    await page.getByRole("button", { name: "Close anyway" }).click().catch(() => {});
  } else {
    close();
  }
  for (let i = 0; !ended && i < 20; i++) await sleep(500);
  check(mode === "guard" ? "Close anyway ends it" : "closing with nothing under way ends it", ended);
}
fake?.kill();
if (!ended) app.kill();
process.exit(bad ? 1 : 0);
