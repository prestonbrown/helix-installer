// SPDX-License-Identifier: GPL-3.0-or-later
// What the backup step offers: where a backup can go, how much of the printer fits there, and
// the lines the screen says about it. The engine decides what fits; this only reads its answer.
import { formatBytes } from "./text";
import type {
  BackupOption,
  BackupPart,
  BackupPrompt,
  BackupRoom,
  BackupScope,
  BackupTarget,
  KeptBackup,
  Part,
} from "./types";

const PART_NAMES: Record<Part, string> = {
  database: "Print history and settings",
  config: "Printer config",
  gcodes: "Print files",
};

export function partName(p: Part): string {
  return PART_NAMES[p];
}

export function partLine(p: BackupPart): string {
  const files = p.files === 1 ? "1 file" : `${p.files} files`;
  return `${files}, ${formatBytes(p.bytes)}`;
}

/** The parts a backup of only the database and config leaves on the printer. */
export function leftOut(parts: BackupPart[]): BackupPart[] {
  return parts.filter((p) => p.part === "gcodes" && p.files > 0);
}

/** Why the print files are struck out of the list of what a backup holds. */
export function notCopied(r: BackupRoom | null): string {
  return r && !fits(r, "all") ? "Not copied: not enough room" : "Not copied: you chose to leave them out";
}

/** The line under "only history, settings and config": what stays out and its size. */
export function leftOutLine(parts: BackupPart[]): string | null {
  const left = leftOut(parts);
  if (left.length === 0) return null;
  const bytes = left.reduce((n, p) => n + p.bytes, 0);
  return `Leaves out ${left.map((p) => partName(p.part).toLowerCase()).join(" and ")} (${formatBytes(bytes)}).`;
}

function room(prompt: BackupPrompt, target: BackupTarget): BackupRoom | null {
  return target === "computer" ? prompt.computer : prompt.printer;
}

export function fits(r: BackupRoom | null, scope: BackupScope): boolean {
  if (!r) return false;
  return scope === "all" ? r.fits_all : r.fits_small;
}

/** Where the screen starts: the computer when anything fits there, else the printer, and the
 * whole printer when it fits. */
export function startChoice(prompt: BackupPrompt): { target: BackupTarget; scope: BackupScope } {
  for (const target of ["computer", "printer"] as BackupTarget[]) {
    const r = room(prompt, target);
    if (fits(r, "all")) return { target, scope: "all" };
  }
  for (const target of ["computer", "printer"] as BackupTarget[]) {
    if (fits(room(prompt, target), "database_and_config")) return { target, scope: "database_and_config" };
  }
  return { target: "computer", scope: "all" };
}

/** How much room the chosen backup takes there, and what is free. */
export function roomLine(r: BackupRoom, scope: BackupScope): string {
  const need = scope === "all" ? r.need_all : r.need_small;
  const free = r.free_bytes === null ? "free space unknown" : `${formatBytes(r.free_bytes)} free`;
  return `Needs ${formatBytes(need)}, ${free}`;
}

/** The refusal for a choice that does not fit, with both numbers. */
export function shortLine(r: BackupRoom, scope: BackupScope, target: BackupTarget): string | null {
  if (fits(r, scope)) return null;
  const need = scope === "all" ? r.need_all : r.need_small;
  const place = target === "computer" ? "the folder" : "the printer";
  if (r.free_bytes === null) return `The free space in ${r.location} could not be read.`;
  return `This backup needs ${formatBytes(need)}; ${place} has ${formatBytes(r.free_bytes)} free.`;
}

/** Whether the choice names a folder on this computer the engine has not measured yet. */
function unmeasuredFolder(prompt: BackupPrompt, target: BackupTarget, folder: string): boolean {
  return target === "computer" && folder.trim() !== "" && folder.trim() !== prompt.computer.location;
}

/** Whether the screen can send this choice: a backup that fits, or an explicit skip. */
export function canSend(prompt: BackupPrompt, target: BackupTarget, scope: BackupScope, skip: boolean, folder: string): boolean {
  if (skip) return true;
  // A folder the engine has not measured yet is checked when it is sent.
  if (unmeasuredFolder(prompt, target, folder)) return true;
  return fits(room(prompt, target), scope);
}

/** The engine's refusal of the last choice, while the screen cannot say more itself. Where
 * the prompt measured the current choice, its own room line and shortLine speak with today's
 * numbers, and the refusal would describe a choice the user has already changed. */
export function refusalLine(prompt: BackupPrompt, target: BackupTarget, folder: string): string | null {
  if (!prompt.short) return null;
  if (unmeasuredFolder(prompt, target, folder) || !room(prompt, target)) return prompt.short;
  return null;
}

function when(unix: number, timeZone?: string): string {
  return new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeStyle: "short", timeZone }).format(
    new Date(unix * 1000),
  );
}

/** A backup kept on the printer, on its card: when it was taken, in the user's own time zone
 * (`timeZone` only for tests), and its size. */
export function keptLine(k: KeptBackup, timeZone?: string): string {
  return `${when(k.created_unix, timeZone)}, ${formatBytes(k.bytes)}`;
}

/** The question before a backup kept on the printer is deleted; its folder is shown under it. */
export function deleteQuestion(k: KeptBackup): string {
  return `Delete this backup from the printer? It frees ${formatBytes(k.bytes)}, and it can't be undone.`;
}

/** Said under a printer's kept backups when the app has no SSH login to delete them with;
 * null when every one can be deleted. */
export function keptDeleteNote(list: KeptBackup[]): string | null {
  return list.some((k) => !k.can_delete)
    ? "This app has no SSH login for this printer, so it can't delete these."
    : null;
}

/** A backup's title on the restore screen: the printer, the name and address it was taken
 * from, and when, in the user's own time zone (`timeZone` only for tests). */
export function backupTitle(
  b: Pick<BackupOption, "printer_name" | "host_name" | "address" | "created_unix">,
  timeZone?: string,
): string {
  const from = b.host_name ? `${b.host_name} at ${b.address}` : b.address;
  return `${b.printer_name} (${from}), ${when(b.created_unix, timeZone)}`;
}
