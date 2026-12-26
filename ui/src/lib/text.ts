// SPDX-License-Identifier: GPL-3.0-or-later
// Wording the screens share, keyed by the manifest step type the engine reports.
import type { Busy, BusyAmount, Choice, DoneKind, FinishNote, RunTask, SearchView, StageKind } from "./types";

const STEP_LABELS: Record<string, string> = {
  info: "Getting ready",
  user_action: "A step on your printer",
  ask: "A question about your printer",
  probe: "Checking your printer",
  require: "Checking your printer's software version",
  download: "Downloading files",
  write_stick: "Copying files to the USB stick",
  wait_for: "Waiting for your printer",
  ssh_login: "Connecting to your printer",
  ssh_run: "Setting up your printer",
  keep_gcodes: "Keeping your print files",
  moonraker_gcode: "Switching your printer's screen",
  moonraker_update: "Updating HelixScreen",
  helix_install: "Installing HelixScreen",
  serial_flash: "Writing HelixScreen to the screen",
  backup: "Backing up your printer",
  restore_backup: "Restoring your backup",
};

/** The step's name in the strip. Before the run's point of no return the HelixScreen
 * installer only checks the printer (`install.sh --dry-run`), so it is not called installing. */
export function stepLabel(kind: string | null, committed: boolean, task?: RunTask): string {
  if (kind === "helix_install" && task === "remove") return "Removing HelixScreen";
  if (kind === "helix_install" && !committed) return "Checking your printer";
  if (kind === "helix_install" && task === "update") return "Updating HelixScreen";
  return (kind && STEP_LABELS[kind]) || "Installing";
}


/** What must not happen while `kind` runs: a screen flashed over USB must stay plugged in. */
export function keepOnLabel(kind: string | null): string {
  return kind === "serial_flash" ? "Do not unplug the K-Touch" : "Do not turn off your printer";
}

/** How long the step takes, from the lab's timed runs on nine printers: installs and updates 1
 * to 5 minutes, removals up to 2, a K-Touch about 3. */
function takesText(kind: string | null, task?: RunTask): string {
  if (kind === "serial_flash") return "This takes about 3 minutes.";
  if (kind === "helix_install") {
    return task === "remove" ? "Most printers take 1 to 2 minutes." : "Most printers take 1 to 5 minutes.";
  }
  return "This can take several minutes.";
}

/** Whether a step's own message already tells the user to keep the printer on or plugged in. */
function warnsAlready(message: string): boolean {
  return /\bdo not (power|turn|switch) (it |the printer |your printer )?off\b|\bdo not unplug\b/i.test(message);
}

/** The callout under a running step after the point of no return, or null when the screen
 * already says all of it: the step's message warns, and the clock gives the usual time. */
export function progressWarning(
  kind: string | null,
  message: string,
  expectedS: number | null,
  task?: RunTask,
): string | null {
  const keep = warnsAlready(message) ? null : `${keepOnLabel(kind)}.`;
  const takes = expectedS ? null : takesText(kind, task);
  const lines = [keep, takes].filter((l) => l !== null);
  return lines.length ? lines.join(" ") : null;
}

/** How to leave the printer before trying a stopped step again. */
export function retryAdvice(kind: string | null): string {
  return kind === "serial_flash"
    ? "Keep the K-Touch plugged into this computer"
    : "Leave the printer switched on and connected to your network";
}

/** What the printer is in now, after a run of `task` stopped part-way through `kind`. */
export function stoppedState(kind: string | null, task?: RunTask): string {
  if (task === "remove" && (kind === "helix_install" || kind === "moonraker_gcode")) {
    return "HelixScreen is only partly removed. The printer's screen may be blank, or may still show HelixScreen, until the removal finishes.";
  }
  if (task === "switch_back" && kind === "moonraker_gcode") {
    return "The installer asked your printer to show its other screen again, and the switch did not finish. The printer's screen may be blank or restarting. HelixScreen is still installed.";
  }
  switch (kind) {
    case "serial_flash":
      return "HelixScreen was being written to the K-Touch. It may not start, or its screen may stay blank, until it is written again. This cannot damage it: its chip always accepts a new write over USB.";
    case "helix_install":
      return "HelixScreen is only partly installed. The printer's screen may be blank, or may still show the old screen, until the install finishes.";
    case "ssh_run":
      return "The printer's software is partly changed. The printer may restart or show an unusual screen until this step finishes.";
    case "wait_for":
      return "The printer has been changed and the installer is waiting for it to start up again. Some printers take a long time to start after an update.";
    case "restore_backup":
      return "Only part of the backup was written back. The printer's web pages may not load until the restore finishes.";
    case "moonraker_gcode":
    case "moonraker_update":
      return "The installer asked your printer to switch to HelixScreen, and the switch did not finish. The printer's screen may be blank or restarting.";
    default:
      return `The installer has already changed your printer, and it stopped before the end. The printer may not work normally until the ${runNoun(task)} is finished.`;
  }
}

/** `s` as a sentence: capitalised unless it starts with a file's name, with a full stop when it
 * has no closing punctuation. */
export function sentence(s: string): string {
  if (/^[\w-]+\.\w/.test(s)) return s.replace(/([^.!?])$/, "$1.");
  return s ? s[0].toUpperCase() + s.slice(1).replace(/([^.!?])$/, "$1.") : s;
}

/** What a run that stopped before its point of no return says it changed. Keeping print files
 * may still have moved some (`notes`), so those are named first and the rest is "nothing else". */
export function unchangedLines(notes: FinishNote[]): string[] {
  return notes.length
    ? [...notes.map((n) => sentence(n.text)), "Nothing else on your printer was changed."]
    : ["Nothing on your printer was changed."];
}

/** Text with an empty line between its paragraphs, as those paragraphs. */
export function paragraphs(text: string): string[] {
  return text.split(/\n\s*\n/).filter((p) => p.trim());
}

export interface Finish {
  heading: string;
  lines: string[];
  /** The folder the notes name, and whether it is on this computer. */
  folder: { path: string; here: boolean } | null;
  warnings: string[];
}

/** The folder a run's notes are about, and whether it is on this computer. */
export function noteFolder(notes: FinishNote[]): Finish["folder"] {
  const at = notes.find((n) => n.path);
  return at?.path ? { path: at.path, here: !at.on_printer } : null;
}

/** The finish screen. `printer` is the printer as a sentence names it (`printerWord`). A run that
 * saw HelixScreen running there (`running`) says so. A run that found HelixScreen current is a success that changed
 * nothing; one that ended with a note says what to check. A run that has seen the printer back
 * from its own restart (`restarted`) never says it may restart. An update names the version it
 * installed (`updatedTo`); only a first install says HelixScreen is installed. What the run
 * kept for the user follows (`kept`), and the ones that did not go as planned are `warnings`. */
export function finishScreen(
  kind: DoneKind | null,
  note: string | null,
  printer: string,
  updatedTo: string | null = null,
  kept: FinishNote[] = [],
  task: RunTask = "install",
  restoresTo: string | null = null,
  restarted = false,
  running = false,
): Finish {
  const keptLines = kept.filter((n) => !n.warn).map((n) => sentence(n.text));
  const warnings = kept.filter((n) => n.warn).map((n) => sentence(n.text));
  const folder = noteFolder(kept);
  if (task === "backup") {
    const made = keptLines.length > 0 || warnings.length > 0;
    const onPrinter = kept.some((n) => n.on_printer);
    return {
      heading: made ? "Your printer is backed up" : "No backup was made",
      lines: [...keptLines, onPrinter ? "Nothing else on your printer was changed." : "Nothing on your printer was changed."],
      folder,
      warnings,
    };
  }
  if (task === "switch_back") {
    const screen = restoresTo?.replace(/, with .*$/, "") ?? "its other screen";
    return {
      heading: `Your printer is back on ${screen}`,
      lines: ["HelixScreen is still installed.", ...keptLines],
      folder,
      warnings,
    };
  }
  if (task === "remove" && restoresTo && /\bno screen\b/.test(restoresTo)) {
    return {
      heading: "HelixScreen is removed",
      lines: [
        "Your printer's screen now stays blank, because Forge-X was set to show none before HelixScreen. Use the printer from a browser.",
        "To turn a screen on, type SET_MOD PARAM=display VALUE=GUPPY in the printer's console.",
        ...keptLines,
      ],
      folder,
      warnings,
    };
  }
  if (task === "remove" || task === "restore_backup") {
    const restart = restarted ? `Your ${printer} has restarted.` : `Your ${printer} may restart on its own.`;
    const backOn = `Your ${printer} ${restarted ? "has restarted and " : ""}is back on ${restoresTo}.`;
    const back = task === "remove" && restoresTo ? `${backOn}${restarted ? "" : " It may restart on its own."}` : restart;
    return {
      heading: task === "remove" ? "HelixScreen is removed" : "Your backup is restored",
      lines: [note ? sentence(note) : back, ...keptLines],
      folder,
      warnings,
    };
  }
  if (kind === "up_to_date") {
    return {
      heading: "HelixScreen is up to date",
      lines: [sentence(note ?? ""), ...unchangedLines(kept.filter((n) => !n.warn))].filter((l) => l),
      folder,
      warnings,
    };
  }
  return {
    heading: updatedTo ? `HelixScreen updated to ${updatedTo}` : "HelixScreen is installed",
    lines: [
      ...(note
        ? paragraphs(note).map(sentence)
        : [
            running
              ? `HelixScreen is running on your ${printer}. You can use its screen now.`
              : restarted
                ? `Your ${printer} has restarted, and its screen shows HelixScreen.`
                : `Your ${printer} may restart on its own. When it has, its screen shows HelixScreen.`,
          ]),
      ...keptLines,
    ],
    folder,
    warnings,
  };
}

/** What the run is called wherever the app names it: "Stop the install", "Install stopped". */
export function runNoun(task: RunTask | undefined): string {
  if (task === "remove") return "removal";
  if (task === "restore_backup") return "restore";
  if (task === "backup") return "backup";
  if (task === "switch_back") return "switch";
  if (task === "update") return "update";
  return "install";
}

/** `runNoun` with its article: "an install", "a removal". */
export function aRun(task: RunTask | undefined): string {
  const noun = runNoun(task);
  return `${/^[aeiou]/.test(noun) ? "an" : "a"} ${noun}`;
}

/** What the run needs a login for: "to install HelixScreen". */
export function runPurpose(task: RunTask | undefined): string {
  if (task === "remove") return "remove HelixScreen";
  if (task === "restore_backup") return "restore your backup";
  if (task === "backup") return "back it up";
  if (task === "switch_back") return "switch its screen back";
  if (task === "update") return "update HelixScreen";
  return "install HelixScreen";
}

/** The heading of a run the user stopped before it changed anything. */
export function stoppedHeading(task: RunTask | undefined): string {
  const noun = runNoun(task);
  return `${noun[0].toUpperCase()}${noun.slice(1)} stopped`;
}

/** The heading of a run the installer turned down. Only an install or update whose printer does
 * not meet what it needs is one the installer can't do; anything else may work on another try. */
export function refusedHeading(task: RunTask | undefined, kind: string | null, fixable = false): string {
  if (unsupported(task, kind, fixable)) return "This printer can't be set up automatically";
  return `The ${runNoun(task)} didn't start`;
}

/** Whether the printer itself is what an install or update turned down, for good: not something
 * the user can put right (`fixable`). */
export function unsupported(task: RunTask | undefined, kind: string | null, fixable = false): boolean {
  return !fixable && kind === "require" && (task === undefined || task === "install" || task === "update");
}

export function isUrl(s: string | null | undefined): s is string {
  return !!s && /^https?:\/\//.test(s);
}

/** Where to look for each picture, in order: the copy built into the app, then the published
 * one beside the printer list. Duplicates and pictures that resolve nowhere are left out. */
export function photoUrls(photos: (string | null | undefined)[], base: string | null): string[] {
  const out: string[] = [];
  for (const p of photos) {
    for (const url of [imageUrl(p, null), imageUrl(p, base)]) {
      if (url && !out.includes(url)) out.push(url);
    }
  }
  return out;
}

/** A manifest image path made absolute against where the printer list came from. */
export function imageUrl(src: string | null | undefined, base: string | null): string | null {
  if (!src) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(src)) return src;
  if (!base) return src;
  try {
    return new URL(src, base).toString();
  } catch {
    return null;
  }
}

export function formatBytes(n: number): string {
  const units = ["bytes", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  return i === 0 ? `${v} ${units[0]}` : `${v.toFixed(v < 10 ? 1 : 0)} ${units[i]}`;
}

/** The heading of a confirm: a caution the user may continue past has one, a routine confirm
 * has none. */
export function confirmHeading(warn: boolean | undefined, heading?: string): string | null {
  return warn ? (heading ?? "Check this before you continue") : null;
}

/** The recovery screen's line for print files the run set aside and has not put back. */
export function setAsideText(set: { count: number; path: string }, task?: RunTask): string {
  const files = set.count === 1 ? "1 print file is" : `${set.count} print files are`;
  return `Your ${files} safe on the printer in ${set.path}. Finishing the ${runNoun(task)} puts them back, and so does running the installer on this printer again later.`;
}

/** A running clock: `1:35`, or `1:02:05` past an hour. */
export function clockText(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const two = (n: number) => String(n).padStart(2, "0");
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return h > 0 ? `${h}:${two(m)}:${two(s % 60)}` : `${m}:${two(s % 60)}`;
}

/** How long a wait usually takes, in the user's words. */
export function usuallyText(expectedS: number): string {
  const minutes = Math.max(1, Math.round(expectedS / 60));
  return `Usually about ${minutes} ${minutes === 1 ? "minute" : "minutes"}.`;
}

/** The longest answer label that still reads well centred in a tile. */
const kTileLabelChars = 40;

/** Whether a question's answers read better as a list of full-width rows than as tiles: when
 * none has a picture and at least one says more than fits a tile. */
export function answersAsList(choices: Choice[]): boolean {
  return !choices.some((c) => c.image) && choices.some((c) => c.detail || c.label.length > kTileLabelChars);
}

/** Every run stage's name on the run screen. The engine decides the stages; this is the only
 * place they are worded. */
export const STAGE_LABELS: Record<StageKind, string> = {
  connect: "Connect to your printer",
  back_up: "Back up your printer",
  restore: "Restore your backup",
  download: "Download HelixScreen",
  send: "Send it to your printer",
  check: "Check your printer",
  install: "Install HelixScreen",
  update: "Update HelixScreen",
  remove: "Remove HelixScreen",
  restart: "Restart your printer",
  start: "Start HelixScreen",
  wait: "Wait for your printer",
  stick: "Copy files to the USB stick",
  flash: "Write HelixScreen to the screen",
};

/** The busy screen's heading for a stage while it runs, when the engine names nothing more. */
export const STAGE_HEADINGS: Record<StageKind, string> = {
  connect: "Connecting to your printer",
  back_up: "Backing up your printer",
  restore: "Restoring your backup",
  download: "Downloading HelixScreen",
  send: "Sending HelixScreen to your printer",
  check: "Checking your printer",
  install: "Installing HelixScreen",
  update: "Updating HelixScreen",
  remove: "Removing HelixScreen",
  restart: "Restarting your printer",
  start: "Starting HelixScreen",
  wait: "Waiting for your printer",
  stick: "Copying files to the USB stick",
  flash: "Writing HelixScreen to the screen",
};

/** The busy screen's heading: what the engine says it is doing, else the current stage. */
export function busyHeading(busy: Busy): string {
  if (busy.doing) return busy.doing;
  const current = busy.stages.find((s) => s.state === "current");
  return current ? STAGE_HEADINGS[current.kind] : "Working";
}

/** Everything the busy screen says in words: its heading and the step's own message under it. */
export function busyWords(busy: Busy): string {
  return busy.why ? `${busyHeading(busy)} ${busy.why}` : busyHeading(busy);
}

/** A measured amount in the user's words. The HelixScreen installer's own steps only move the
 * bar: counted out beside the list of stages, they read as a second, different count. */
export function amountText(a: BusyAmount): string | null {
  if (a.unit === "bytes") return `${formatBytes(a.done)} of ${formatBytes(a.total)}`;
  if (a.unit === "files") return `${a.done} of ${a.total} files`;
  return null;
}

/** How far a search for printers has got, in one line. */
export function searchLine(v: SearchView): string {
  if (v.stage === "asking") {
    if (v.answered === 0) return "Nothing answered on that network.";
    return v.answered === 1
      ? "Asking the one address that answered what it is"
      : `Asking the ${v.answered} addresses that answered what they are`;
  }
  if (v.addresses === 0) return "Looking for printers";
  const answered = v.answered === 1 ? "1 answered" : `${v.answered} answered`;
  return `${v.tried} of ${v.addresses} addresses tried, ${answered}`;
}
