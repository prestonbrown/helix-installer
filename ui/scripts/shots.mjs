// SPDX-License-Identifier: GPL-3.0-or-later
// Captures every screen headless, against the mock layer, in light and dark at the two window
// sizes the app is designed for. Usage: node scripts/shots.mjs <output dir>
// CHROMIUM=<path> picks the browser binary when Playwright's own revision is not installed.
import { mkdirSync, readdirSync, existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { chromium } from "playwright";
import { createServer } from "vite";

const out = process.argv[2];
// An optional second argument keeps only the shots whose name matches it (a regular expression).
const only = process.argv[3] ? new RegExp(process.argv[3]) : null;
if (!out) {
  console.error("usage: node scripts/shots.mjs <output dir>");
  process.exit(2);
}
mkdirSync(out, { recursive: true });

function browserPath() {
  if (process.env.CHROMIUM) return process.env.CHROMIUM;
  const root = join(homedir(), ".cache/ms-playwright");
  if (!existsSync(root)) return undefined;
  const shell = readdirSync(root)
    .filter((d) => d.startsWith("chromium_headless_shell-"))
    .sort()
    .pop();
  return shell ? join(root, shell, "chrome-headless-shell-linux64/chrome-headless-shell") : undefined;
}

const install = async (page) => {
  await page.waitForSelector(".candidate");
  await page.getByRole("button", { name: "Install HelixScreen" }).first().click();
};

// The manual, backup and restore screens are longer than the window; their sticky button bar
// would otherwise sit over the content in a full-page capture.
const tall = (p) => p.setViewportSize({ width: p.viewportSize().width, height: 1500 });
const task = (button) => async (page) => {
  await page.waitForSelector(".candidate");
  await page.getByRole("button", { name: button }).first().click();
};
const remove = task("Remove HelixScreen");
const restore = task("Restore from a backup");
const backUp = task("Back up this printer");

const shots = [
  ["picker", "picker", async (p) => p.waitForSelector(".candidate >> nth=2")],
  [
    "picker-not-listed",
    "picker",
    async (p) => {
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByRole("radio", { name: /Creality K1/ }).click();
      await p.getByPlaceholder("192.168.1.50").fill("192.168.1.50");
    },
  ],
  ["picker-photos", "picker_photos", async (p) => (await p.waitForSelector(".candidate >> nth=3"), p.waitForFunction(() => [...document.images].every((i) => i.complete && i.naturalWidth > 0)))],
  ["picker-models", "picker_models", async (p) => (await p.waitForSelector(".candidate >> nth=3"), p.waitForFunction(() => document.querySelectorAll(".candidate img").length === 4 && [...document.images].every((i) => i.complete && i.naturalWidth > 0)))],
  [
    "picker-photos-models",
    "picker_photos",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.waitForFunction(() => document.images.length > 5 && [...document.images].every((i) => i.complete && i.naturalWidth > 0));
    },
  ],
  [
    "picker-network",
    "picker",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("192.168.30.x");
    },
  ],
  [
    "picker-network-refused",
    "picker",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("8.8.8.0/24");
      await p.getByRole("button", { name: "Search this network" }).click();
      await p.getByRole("alert").waitFor();
    },
  ],
  [
    "picker-network-unreadable",
    "picker",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("my printer");
      await p.getByRole("button", { name: "Search this network" }).click();
      await p.getByRole("alert").waitFor();
    },
  ],
  [
    "picker-network-found",
    "picker_forgex",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("192.168.30.0/24");
      await p.getByRole("button", { name: "Search this network" }).click();
      await p.waitForSelector(".candidate >> nth=2");
    },
  ],
  [
    "picker-network-empty",
    "picker",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("10.9.0.x");
      await p.getByRole("button", { name: "Search this network" }).click();
      await p.getByRole("status").waitFor();
    },
  ],
  ["confirm", "confirm", async (p) => (await install(p), p.getByRole("button", { name: "Continue" }).waitFor())],
  ["warn", "warn", async (p) => (await install(p), p.getByRole("button", { name: "Continue anyway" }).waitFor())],
  ["info", "info", async (p) => (await install(p), p.getByRole("button", { name: "Next" }).waitFor())],
  ["user-action", "user_action", async (p) => (await install(p), p.getByRole("button", { name: "I've done this" }).waitFor())],
  ["ask", "ask", async (p) => (await install(p), p.waitForSelector(".answer"))],
  ["login", "login", async (p) => (await install(p), p.getByText("Sign in to your printer").waitFor())],
  [
    "login-key",
    "login",
    async (p) => {
      await install(p);
      await p.getByText("Use my SSH key instead of a password").click();
      await p.getByText("Key passphrase").waitFor();
    },
  ],
  ["sudo-password", "sudo", async (p) => (await install(p), p.getByText("Your printer needs your password").waitFor())],
  ["choose-drive", "drive", async (p) => (await install(p), p.waitForSelector(".drive"))],
  ["choose-drive-empty", "drive_empty", async (p) => (await install(p), p.getByText("Check again").waitFor())],
  ["progress", "progress", async (p) => (await install(p), await p.waitForSelector(".busy-stages"), p.waitForFunction(() => [...document.images].every((i) => i.complete && i.naturalWidth > 0)))],
  ["busy-download", "busy_download", async (p) => (await install(p), p.waitForSelector(".busy-stages"))],
  [
    "picker-searching",
    "picker_searching",
    async (p) => {
      await p.getByText(/addresses tried/).waitFor();
      await p.waitForTimeout(1500);
    },
  ],
  [
    "picker-network-searching",
    "picker",
    async (p) => {
      await tall(p);
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.30.0/24").fill("192.168.30.0/24");
      await p.getByRole("button", { name: "Search this network" }).click();
      await p.getByText(/addresses tried/).waitFor();
      await p.waitForTimeout(2000);
    },
  ],
  ["done", "done", async (p) => (await install(p), p.getByText("HelixScreen is installed").waitFor())],
  ["done-kept", "done_kept", async (p) => (await install(p), p.getByText("were kept").waitFor())],
  ["done-kept-short", "done_kept_short", async (p) => (await install(p), p.getByText("set aside").waitFor())],
  ["up-to-date", "up_to_date", async (p) => (await install(p), p.getByText("HelixScreen is up to date").waitFor())],
  ["refused", "refused", async (p) => (await install(p), p.getByText("can't be set up").waitFor())],
  ["failed-not-committed", "failed", async (p) => (await install(p), p.getByText("The install stopped").waitFor())],
  ["recovery-kept", "recovery_kept", async (p) => (await install(p), p.getByText("safe on the printer").waitFor())],
  ["recovery", "recovery", async (p) => (await install(p), p.getByText("Get help").waitFor())],
  ["backup", "backup", async (p) => (await tall(p), await remove(p), p.getByText("Back up your printer first").waitFor())],
  [
    "backup-db-only",
    "backup",
    async (p) => {
      await tall(p);
      await remove(p);
      await p.getByText("Only print history, settings and config").click();
    },
  ],
  [
    "backup-short",
    "backup_short",
    async (p) => {
      await tall(p);
      await remove(p);
      await p.getByText("Only print history, settings and config").click();
      await p.getByText("This backup needs 1.6 GB").waitFor();
    },
  ],
  ["backup-printer-refused", "backup_wipe", async (p) => (await tall(p), await remove(p), p.getByText("Not on the printer").waitFor())],
  [
    "backup-skip",
    "backup",
    async (p) => {
      await tall(p);
      await remove(p);
      await p.getByText("Continue without a backup").first().click();
      await p.getByText("Nothing is copied").waitFor();
    },
  ],
  ["backup-only", "backup_only", async (p) => (await tall(p), await backUp(p), p.getByText("Back up your printer").first().waitFor())],
  ["backed-up", "backed_up", async (p) => (await backUp(p), p.getByText("Your printer is backed up").waitFor())],
  ["backed-up-printer", "backed_up_printer", async (p) => (await backUp(p), p.getByText("Your printer is backed up").waitFor())],
  ["restore-choose", "restore_choose", async (p) => (await tall(p), await restore(p), p.waitForSelector(".answer"))],
  ["restore-conflict", "restore_conflict", async (p) => (await tall(p), await restore(p), p.waitForSelector(".answer"))],
  ["restore-progress", "restore_progress", async (p) => (await tall(p), await restore(p), p.waitForSelector(".busy-stages"))],
  ["moonraker-held", "moonraker_held", async (p) => (await restore(p), p.getByText("I started Moonraker myself").waitFor())],
  [
    "moonraker-held-open",
    "moonraker_held",
    async (p) => {
      await restore(p);
      await p.getByText("I started Moonraker myself").click();
    },
  ],
  ["restored-printer", "restored_printer", async (p) => (await restore(p), p.getByText("Your backup is restored").waitFor())],
  ["picker-kept", "picker_kept", async (p) => p.waitForSelector(".kept li >> nth=1")],
  [
    "picker-kept-confirm",
    "picker_kept",
    async (p) => {
      await p.waitForSelector(".kept li >> nth=1");
      await p.locator(".kept").getByRole("button", { name: "Delete", exact: true }).first().click();
      await p.getByRole("button", { name: "Delete it" }).waitFor();
    },
  ],
  ["removed", "removed", async (p) => (await remove(p), p.getByText("HelixScreen is removed").waitFor())],
  ["removed-restarted", "removed_restarted", async (p) => (await remove(p), p.getByText("HelixScreen is removed").waitFor())],
  [
    "recovery-remove",
    "recovery_remove",
    async (p) => {
      await remove(p);
      await p.getByText("Get help").click();
    },
  ],
  ["resume-banner", "resume", async (p) => (await p.waitForSelector(".banner"), p.waitForSelector(".candidate"))],
  ["picker-empty-linux", "picker_empty", async (p) => p.getByText("No printers found").waitFor()],
  ["picker-empty-macos", "picker_empty&os=macos", async (p) => p.getByText("No printers found").waitFor()],
  ["picker-empty-windows", "picker_empty&os=windows", async (p) => p.getByText("No printers found").waitFor()],
  ["picker-silent", "picker_silent", async (p) => p.waitForSelector(".candidate >> nth=1")],
  ["picker-unsupported", "picker_unsupported", async (p) => p.waitForSelector(".candidate >> nth=2")],
  [
    "progress-wait",
    "progress_wait",
    async (p) => (await install(p), p.waitForSelector(".busy-stages")),
  ],
  [
    "recovery-help-open",
    "recovery",
    async (p) => {
      await install(p);
      await p.getByText("Get help").click();
    },
  ],
  [
    "picker-manual-hint-ad5m",
    "picker",
    async (p) => {
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByRole("radio", { name: /FlashForge Adventurer 5M/ }).click();
    },
  ],
  [
    "picker-manual-no-address",
    "picker",
    async (p) => {
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await tall(p);
      await p.getByRole("button", { name: "Continue" }).click();
      await p.getByRole("alert").waitFor();
    },
  ],
  [
    "picker-manual-probed",
    "picker",
    async (p) => {
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByPlaceholder("192.168.1.50").fill("192.168.1.99");
      await p.getByRole("button", { name: "Continue" }).click();
      await p.getByText("At 192.168.1.99").waitFor();
    },
  ],
  [
    "picker-manual-wrong-model",
    "picker",
    async (p) => {
      await p.waitForSelector(".candidate");
      await p.getByRole("button", { name: "My printer isn't listed" }).click();
      await p.getByRole("radio", { name: /FlashForge Adventurer 5M/ }).click();
      await p.getByPlaceholder("192.168.1.50").fill("192.168.30.182");
      await p.getByRole("button", { name: "Continue" }).click();
      await p.getByRole("button", { name: /^Use / }).waitFor();
    },
  ],
  ["no-printer-list", "no_list", async (p) => p.getByText("Can't load the printer list").waitFor()],
  ["too-new", "too_new", async (p) => p.getByText("Update to 0.3.0 and restart").waitFor()],
  ...["refused", "waits"].map((why) => [
    `update-${why}`,
    `update_${why}`,
    async (p) => {
      await p.getByRole("button", { name: "Update and restart" }).click();
      await p.getByRole("alert").waitFor();
    },
  ]),
  ["too-new-no-update", "too_new_no_update", async (p) => p.getByText("Download the new installer").waitFor()],
];

const server = await createServer({ mode: "mock", server: { port: 5199, strictPort: false }, logLevel: "error" });
await server.listen();
const base = server.resolvedUrls.local[0];
const browser = await chromium.launch({ headless: true, executablePath: browserPath() });
const written = [];
const tooWide = [];
try {
  const capture = async ([w, h, theme]) => {
    const ctx = await browser.newContext({ viewport: { width: w, height: h }, colorScheme: theme });
    for (const [name, screen, ready] of shots.filter(([n]) => !only || only.test(n))) {
      const page = await ctx.newPage();
      await page.goto(`${base}?screen=${screen}`);
      await ready(page);
      await page.mouse.move(0, 0);
      await page.waitForTimeout(250);
      const file = join(out, `${name}-${w}x${h}-${theme}.png`);
      await page.screenshot({ path: file, fullPage: true, animations: "disabled" });
      written.push(file);
      const wide = () =>
        [document.documentElement, ...document.querySelectorAll("body, #app, #app > *, main")].some(
          (e) => e.scrollWidth > e.clientWidth,
        );
      if (await page.evaluate(wide)) tooWide.push(file);
      await page.close();
    }
    await ctx.close();
  };
  const sizes = [
    [960, 720],
    [760, 640],
  ];
  await Promise.all(sizes.flatMap(([w, h]) => ["light", "dark"].map((theme) => capture([w, h, theme]))));
} finally {
  await browser.close();
  await server.close();
}
console.log(written.join("\n"));
if (tooWide.length) {
  console.error(`Wider than the window:\n${tooWide.join("\n")}`);
  process.exit(1);
}
