// SPDX-License-Identifier: GPL-3.0-or-later
// The Tauri commands, typed, with every failure turned into an ApiError whose message a
// first-time user can act on. The engine's own wording stays in `detail` for the support report.
import { invoke } from "@tauri-apps/api/core";
import type {
  AdvanceView,
  AppInfo,
  Busy,
  CandidateView,
  Input,
  KeptBackup,
  Task,
  PrinterView,
  RunSummary,
  SearchView,
} from "./types";

export type ErrorKind =
  | "no_printer_list"
  | "too_new"
  | "unknown_printer"
  | "unknown_run"
  | "not_an_address"
  | "network_refused"
  | "choose_model"
  | "unsupported"
  | "storage"
  | "run_committed"
  | "moonraker_stopped"
  | "not_deleted"
  | "update_not_downloaded"
  | "update_refused"
  | "update_by_hand"
  | "update_failed"
  | "update_waits"
  | "unexpected";

const MESSAGES: Record<ErrorKind, string> = {
  no_printer_list:
    "The installer couldn't load its list of printers. Check that this computer is connected to the internet, then try again.",
  too_new: "This installer is too old for the current printer list. Update the installer to continue.",
  unknown_printer: "That printer isn't in the list any more. Search again.",
  unknown_run: "That install can't be found on this computer any more.",
  not_an_address:
    "That doesn't look like a printer address. It should be four numbers with dots, like 192.168.1.50.",
  network_refused:
    "Only a home or office network can be searched, and no more than 254 addresses at once. Try 192.168.1.0/24.",
  choose_model: "Pick your printer's model first.",
  unsupported: "The installer can't set up this printer.",
  storage:
    "The installer couldn't save its progress on this computer. Check that the disk isn't full, then try again.",
  run_committed:
    "This install has already changed your printer, so it can't be put aside. Continue it to finish setting up the printer.",
  moonraker_stopped:
    "Moonraker is stopped on your printer. Continue to start it again before you put this aside.",
  not_deleted: "The backup was not deleted.",
  update_not_downloaded:
    "The new version couldn't be downloaded. This installer was not changed and still works. Check that this computer is connected to the internet, then try again.",
  update_refused:
    "The new version was not installed, because the installer couldn't confirm it is genuine. This installer was not changed and still works. You can download the new version yourself from helixscreen.org/installer.",
  update_by_hand:
    "This copy can't update itself. It was not changed and still works. Download the new version from helixscreen.org/installer.",
  update_failed:
    "The new version couldn't be put in place. Close the installer and open it again. If it doesn't open or is still the old version, download the new one from helixscreen.org/installer.",
  update_waits:
    "The new version waits until the work on your printer is finished. Finish it or stop it, then update. This installer was not changed.",
  unexpected: "The installer couldn't do that. Try again, or close the installer and open it again.",
};

export class ApiError extends Error {
  constructor(
    public kind: ErrorKind,
    message: string,
    /** The engine's own words, for the support report. */
    public detail: string,
    /** A guide to follow instead, when there is one. */
    public doc: string | null,
  ) {
    super(message);
  }
}

function isKind(k: unknown): k is ErrorKind {
  return typeof k === "string" && Object.hasOwn(MESSAGES, k);
}

export function toApiError(e: unknown): ApiError {
  if (e && typeof e === "object" && "kind" in e) {
    const o = e as { kind: unknown; message?: unknown; doc?: unknown };
    const detail = typeof o.message === "string" ? o.message : "";
    const doc = typeof o.doc === "string" ? o.doc : null;
    if (isKind(o.kind)) return new ApiError(o.kind, MESSAGES[o.kind], detail, doc);
    return new ApiError("unexpected", MESSAGES.unexpected, detail, doc);
  }
  const detail = typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
  return new ApiError("unexpected", MESSAGES.unexpected, detail, null);
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    throw toApiError(e);
  }
}

export const appInfo = () => call<AppInfo>("app_info");
/** Opens an https page in the user's own browser. */
export const openPage = (url: string) => call<void>("open_page", { url });
export const installUpdate = () => call<void>("install_update");
/** The newer version the startup update check found, or null. */
export const pendingUpdate = () => call<string | null>("pending_update");
export const printers = () => call<PrinterView[]>("printers");
export const discover = () => call<CandidateView[]>("discover");
export const addManualHost = (ip: string) => call<CandidateView>("add_manual_host", { ip });
/** Looks through the one network the user typed (`192.168.30.0/24` or `192.168.30.x`). */
export const searchNetwork = (text: string) => call<CandidateView[]>("search_network", { text });
export const startRun = (candidateKey: string, printerId?: string | null) =>
  call<string>("start_run", { candidateKey, printerId: printerId ?? null });
/** Starts the printer's removal or restore-from-backup run. */
export const startTask = (candidateKey: string, task: Task) =>
  call<string>("start_task", { candidateKey, printerId: null, task });
export const advance = (runId: string, input?: Input | null) =>
  call<AdvanceView>("advance", { runId, input: input ?? null });
/** Asks a run that is working to stop; its `advance` then ends cancelled, unless the printer
 * was already changed. */
export const stopRun = (runId: string) => call<void>("stop_run", { runId });
/** Starts what a refused run was for again, asking the printer afresh. The new run's id. */
export const startAgain = (runId: string) => call<string>("start_again", { runId });
/** Closes the app although a printer is part-way changed. */
export const closeAnyway = () => call<void>("close_anyway");
/** What the run is busy with now, while `advance` is still running a long step. */
export const runBusy = (runId: string) => call<Busy | null>("run_busy", { runId });
/** How far the running search of a typed network, or of this computer's own networks, has got. */
export const searchProgress = (network: boolean) => call<SearchView | null>("search_progress", { network });
export const unfinishedRuns = () => call<RunSummary[]>("unfinished_runs");
export const dismissRun = (runId: string) => call<void>("dismiss_run", { runId });
/** The user started Moonraker by hand. True when the run, which changed nothing, was closed. */
export const forgetMoonraker = (runId: string) => call<boolean>("forget_moonraker", { runId });
export const exportBundle = (runId: string, mask: boolean) =>
  call<string>("export_bundle", { runId, mask });
/** The finished backups kept on this card's printer, newest first. */
export const printerBackups = (candidateKey: string) => call<KeptBackup[]>("printer_backups", { candidateKey });
/** Deletes one backup kept on the printer, then lists what is left. */
export const deletePrinterBackup = (candidateKey: string, path: string) =>
  call<KeptBackup[]>("delete_printer_backup", { candidateKey, path });
export const recordPrinter = (candidateKey: string) =>
  call<string>("record_printer", { candidateKey });

/** What to tell the user when starting the printer they picked failed. A refusal of the model
 * they chose says to choose again rather than only that the printer can't be set up. */
export function pickFailure(e: ApiError): string {
  if (e.kind !== "unsupported") return e.message;
  if (e.detail.includes("answers as a different model")) {
    return "This printer answers as a different model from the one you picked. Pick another model, or go back to the printers found.";
  }
  if (e.detail === "printer not recognized") {
    return "Your printer answered, but it isn't one the installer knows. The install guide shows how to set it up by hand.";
  }
  return e.message;
}
