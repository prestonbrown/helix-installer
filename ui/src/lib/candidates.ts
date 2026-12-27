// SPDX-License-Identifier: GPL-3.0-or-later
// What the picker says about each printer it found, by how it is reached and what it runs.
import { sentence } from "./text";
import type { CandidateView, PrinterView, RunInfo, RunSummary } from "./types";

/** Where the candidate is: its network address, or the USB port a screen is plugged into. */
export function whereLine(c: CandidateView): string {
  return c.connection === "usb" ? `Connected by USB (${c.address})` : `At ${c.address}`;
}

/** The status of a candidate ready to start. A screen on USB is only read once its install
 * starts, since opening its port restarts it, so what it runs is not known yet. */
export function readyLine(c: CandidateView): string {
  if (c.helix_version && c.helix_offer?.newer) {
    return `HelixScreen ${c.helix_version} is installed, and ${c.helix_offer.newest} is available`;
  }
  if (c.helix_version && c.helix_offer) return `HelixScreen ${c.helix_version} is installed and up to date`;
  if (c.helix_version) return `HelixScreen ${c.helix_version} is installed`;
  if (c.helix_version === "") return "HelixScreen is installed";
  if (c.connection === "usb") return "The installer checks what it runs before changing anything";
  return "Ready to install";
}

/** The button that starts a ready candidate; `null` for a printer already on the newest
 * release, which has nothing to update. */
export function startLabel(c: CandidateView): string | null {
  if (c.helix_offer && !c.helix_offer.newer) return null;
  if (c.connection === "usb" && c.helix_version === null) return "Install or update HelixScreen";
  if (c.helix_version === "") return "Check for an update";
  return c.helix_version !== null ? "Update HelixScreen" : "Install HelixScreen";
}

/** The other screen's name inside a sentence: the printer list may add what else is kept. */
export function screenName(restoresTo: string): string {
  return restoresTo.replace(/, with .*$/, "");
}

/** The button that takes the printer off HelixScreen. */
export function removeLabel(remove: NonNullable<CandidateView["remove"]>): string {
  if (!remove.keeps_installed) return "Remove HelixScreen";
  return `Switch back to ${remove.restores_to ? screenName(remove.restores_to) : "the other screen"}`;
}

/** What that button does, under the card's status. */
export function removeLine({ restores_to: restoresTo, keeps_installed }: NonNullable<CandidateView["remove"]>): string {
  if (keeps_installed) return "Switching back backs up the printer first and leaves HelixScreen installed.";
  return restoresTo
    ? `Removing it backs up the printer, then puts back ${restoresTo}.`
    : "Removing it backs up the printer first.";
}

/** A MAC address, or its last three bytes, glued to the end of a host name by an image that
 * makes names unique (`voron-b827eb1a2b3c`, `k1-dc:a6:32:01:02:03`, `mainsailos-1a2b3c`). Hex
 * that is all digits or all letters reads as part of the name and stays. */
const MAC_SUFFIX = /[-_](?:[0-9a-f]{2}[:-]?){5}[0-9a-f]{2}$|[-_][0-9a-f]{6}$/i;

function hostTitle(host: string | null): string | null {
  const h = host?.trim();
  if (!h) return null;
  const m = h.match(MAC_SUFFIX);
  if (!m) return h;
  const hex = m[0].slice(1).replace(/[:-]/g, "");
  const plain = hex.length === 12 || (/[0-9]/.test(hex) && /[a-f]/i.test(hex));
  const rest = h.slice(0, m.index);
  return plain && rest ? rest : h;
}

/** The printer list's name for a printer, for a heading: a list of the systems it covers in
 * brackets says nothing about the one in front of the user. */
function plainName(name: string): string {
  return /^Klipper host\b/.test(name) ? "Klipper printer" : name;
}

/** The printer in the middle of a sentence ("Your ..."): the model when it is known, and just
 * "printer" when all there is names several. */
export function printerWord(p: { model: string | null; printer_name: string }): string {
  return p.model ?? (/[/(]| or /.test(p.printer_name) ? "printer" : p.printer_name);
}

/** The card's heading: the model the printer database names, else what the installer takes the
 * printer for. */
export function cardTitle(c: CandidateView): string {
  return nameLines(c.model ?? c.name, null).title;
}

/** The name the printer goes by on the network, under its card's heading. */
export function cardSubtitle(c: CandidateView): string | null {
  return nameLines(c.model ?? c.name, c.host_name).subtitle;
}

/** A printer's name for a heading: what it is, over the name it gives itself, which is often
 * its computer's (`linaro-alip`). Picker cards and the run's header both use it. */
export function nameLines(displayName: string, hostName: string | null): { title: string; subtitle: string | null } {
  return { title: plainName(displayName), subtitle: hostTitle(hostName) };
}

/** Whether the printer list's name for a printer covers `model`: "QIDI Q2 / Max 4 / Plus 5" is
 * the Q2 too, and the Klipper host entry is for every printer with its own computer. */
function covers(printerName: string, model: string): boolean {
  if (/^Klipper host\b/.test(printerName)) return true;
  const m = model.trim().toLowerCase();
  const names = printerName.toLowerCase().replace(/ with .*$/, "").split("/");
  return names.some((n) => m === n.trim() || m.endsWith(` ${n.trim()}`));
}

/** Which printer's steps the installer runs, when the model the printer database names is
 * another: a detected Creality K1 SE set up with the K1 steps says so. */
export function stepsLine(model: string | null, printerName: string): string | null {
  if (!model || covers(printerName, model)) return null;
  return `Uses the steps for ${printerName}`;
}

/** A ready card's `stepsLine`: the steps it would start with. */
export function cardStepsLine(c: CandidateView): string | null {
  return c.status === "ready" ? stepsLine(c.model, c.name) : null;
}

/** The run's header names the printer as its card did. */
export function runHeading(run: RunInfo): { title: string; subtitle: string | null } {
  return nameLines(run.model ?? run.printer_name, run.host_name);
}

/** Which printer an unfinished run is on, for someone with more than one: its own name when it
 * has one, and its address. */
export function runPlace(r: RunSummary): string {
  const at = r.address.includes("/") || /^COM\d/i.test(r.address) ? `on ${r.address}` : `at ${r.address}`;
  const own = hostTitle(r.host_name);
  return own ? `${own}, ${at}` : at[0].toUpperCase() + at.slice(1);
}

/** What a card says about a printer the installer turns away: that it can't, and why. */
export function unsupportedLines(c: CandidateView): string[] {
  const lines = ["The installer can't set up this printer. Its guide shows how to install by hand."];
  if (c.reason) lines.push(sentence(c.reason));
  return lines;
}

/** The models the user can type an address for: every printer reached over the network,
 * refused ones included, since picking one shows its refusal and guide. A printer found only
 * by USB is pointed at the cable instead. */
export function manualModels(printers: PrinterView[]): { models: PrinterView[]; usbLines: string[] } {
  return {
    models: printers.filter((p) => !p.usb_only),
    usbLines: printers.filter((p) => p.usb_only).map((p) => `${p.name}? Plug it in by USB instead.`),
  };
}

/** What the empty result says to check. The K-Touch driver line is for Windows, the only place
 * a plugged-in screen needs one; the permission line is for macOS, which hides every device on
 * the network from an app that was not allowed to look. */
export function emptyLines(platform: string): string[] {
  const lines = [
    "Check that the printer is switched on and on the same network as this computer.",
    "A printer that isn't connected to a network yet won't show up here.",
  ];
  if (platform === "macos") {
    lines.push("Allow this app under System Settings > Privacy & Security > Local Network, then search again.");
  }
  if (platform === "windows") {
    lines.push("A K-Touch plugged in by USB needs the CH340 USB driver from WCH first.");
  }
  return lines;
}

/** What a card says about a printer that did not answer. */
export const noAnswerLines = {
  status: "This printer didn't answer.",
  checks: [
    "Check that it is switched on and on the same network as this computer.",
    "Printers on their stock software often answer nothing. Choose the model and address instead.",
  ],
  action: "Choose model and address",
};

/** The guide section each refused printer's link points at, and what works for it instead. */
const WORKS_INSTEAD: Record<string, string> = {
  "snapmaker-u1": "Install by hand with root access. The guide has the steps.",
  "qidi-with-a-tjc-screen": "Run HelixScreen as a remote screen on a separate touchscreen device.",
  sovol: "Install by hand, or run HelixScreen as a remote screen.",
  "elegoo-neptune-4": "Run HelixScreen as a remote screen on a separate touchscreen device.",
  "elegoo-centauri-carbon": "Flash COSMOS firmware first, then run this installer again. Stock firmware can't run it.",
  "flashforge-creator-5": "With Z-Mod, update Z-Mod to 1.7.5 or newer, then search again. Reforge brings its own HelixScreen: update it from there.",
  "anycubic-kobra": "Needs community firmware such as Rinkhals, then a remote screen or an on-device install.",
};

/** What works instead for a printer the installer turns away, from the section of the
 * unsupported-printers guide its link names. `null` for any other link. */
export function worksInstead(doc: string | null): string | null {
  const m = doc?.match(/\/easy-installer-unsupported\/?#([\w-]+)$/);
  return (m && WORKS_INSTEAD[m[1]]) || null;
}

/** What "Continue" on the model-and-address path does: start with the picked model, or, with
 * no model picked, ask the address what it is and show it in the list like a printer that was
 * found. Without an address it says what is missing, under the address field. */
export type ManualNext = { kind: "start"; model: string } | { kind: "probe" } | { kind: "need_address"; message: string };

export function manualNext(model: string | null, address: string): ManualNext {
  if (!address.trim()) return { kind: "need_address", message: "Type your printer's address first." };
  return model ? { kind: "start", model } : { kind: "probe" };
}

/** The models to offer in place of the one picked, from what the printer at the typed address
 * answered: the model it was identified as, or the models it could be. Empty when its answer
 * names nothing else to try. */
export function modelOffer(c: CandidateView, picked: string, printers: PrinterView[]): PrinterView[] {
  if (c.status === "ready" && c.printer_id && c.printer_id !== picked) {
    return printers.filter((p) => p.id === c.printer_id);
  }
  if (c.status === "choose") return c.choices.filter((p) => p.id !== picked);
  return [];
}

/** The line that offers `models` in place of the one picked. */
export function modelOfferLine(models: PrinterView[]): string {
  const names = models.map((p) => p.name);
  const list = names.length < 3 ? names.join(" or ") : `${names.slice(0, -1).join(", ")} or ${names[names.length - 1]}`;
  return `It looks like ${list.match(/^[AEIOU]/) ? "an" : "a"} ${list}.`;
}

/** The line under the address field: where this model shows its address, or where printers
 * usually do. */
export function addressHelp(model: PrinterView | undefined): string {
  const where = model?.address_hint ?? "Your printer shows its address on its screen, usually under Settings, then Network or Wi-Fi.";
  return `${where} It is four numbers with dots between them.`;
}
