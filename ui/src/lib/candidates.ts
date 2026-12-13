// SPDX-License-Identifier: GPL-3.0-or-later
// What the picker says about each printer it found, by how it is reached and what it runs.
import { sentence } from "./text";
import type { CandidateView, PrinterView } from "./types";

/** Where the candidate is: its network address, or the USB port a screen is plugged into. */
export function whereLine(c: CandidateView): string {
  return c.connection === "usb" ? `Connected by USB (${c.address})` : `At ${c.address}`;
}

/** The status of a candidate ready to start. A screen on USB is only read once its install
 * starts, since opening its port restarts it, so what it runs is not known yet. */
export function readyLine(c: CandidateView): string {
  if (c.helix_version) return `HelixScreen ${c.helix_version} is installed`;
  if (c.helix_version === "") return "HelixScreen is installed";
  if (c.connection === "usb") return "The installer checks what it runs before changing anything";
  return "Ready to install";
}

/** The button that starts a ready candidate. */
export function startLabel(c: CandidateView): string {
  if (c.connection === "usb" && c.helix_version === null) return "Install or update HelixScreen";
  return c.helix_version !== null ? "Update HelixScreen" : "Install HelixScreen";
}

/** What "Remove HelixScreen" puts back, under the card's status. */
export function removeLine(restoresTo: string | null): string {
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

/** The models an ambiguous printer could be, sharing their common leading words:
 * "FlashForge Adventurer 5M or 5M Pro". */
function modelList(choices: PrinterView[]): string {
  const words = choices.map((p) => p.name.split(" "));
  let common = 0;
  while (words.every((w) => w.length > common + 1 && w[common] === words[0][common])) common++;
  const names = words.map((w, i) => (i === 0 ? w : w.slice(common)).join(" "));
  return names.length <= 1
    ? names.join("")
    : `${names.slice(0, -1).join(", ")} or ${names[names.length - 1]}`;
}

/** The card's heading: the printer's own name when it gives one, else what the installer
 * takes it for. A printer that could be several models is named by those models, since its
 * host name is often a model id (`ad5m`) that says nothing to the user. */
export function cardTitle(c: CandidateView): string {
  if (c.status === "choose" && c.choices.length > 0) return modelList(c.choices);
  return nameLines(c.name, c.host_name).title;
}

/** What the installer takes the printer for, under a title that is the printer's own name. */
export function cardSubtitle(c: CandidateView): string | null {
  if (c.status === "choose" && c.choices.length > 0) return null;
  return nameLines(c.name, c.host_name).subtitle;
}

/** A printer's name for a heading: its own host name over the installer's name for it, or
 * that name alone when it gave none. Picker cards and the run's header both use it. */
export function nameLines(displayName: string, hostName: string | null): { title: string; subtitle: string | null } {
  const own = hostTitle(hostName);
  return own === null ? { title: displayName, subtitle: null } : { title: own, subtitle: displayName };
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
  "elegoo-centauri-carbon": "Flash COSMOS firmware first, then install by hand. Stock firmware can't run it.",
  "flashforge-creator-5": "Z-Mod and Reforge bring HelixScreen with them. Update it from those.",
  "anycubic-kobra": "Needs community firmware such as Rinkhals, then a remote screen or an on-device install.",
};

/** What works instead for a printer the installer turns away, from the section of the
 * unsupported-printers guide its link names. `null` for any other link. */
export function worksInstead(doc: string | null): string | null {
  const m = doc?.match(/\/easy-installer-unsupported\/?#([\w-]+)$/);
  return (m && WORKS_INSTEAD[m[1]]) || null;
}

/** The line under the address field: where this model shows its address, or where printers
 * usually do. */
export function addressHelp(model: PrinterView | undefined): string {
  const where = model?.address_hint ?? "Your printer shows its address on its screen, usually under Settings, then Network or Wi-Fi.";
  return `${where} It is four numbers with dots between them.`;
}
