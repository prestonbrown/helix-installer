// SPDX-License-Identifier: GPL-3.0-or-later
// The shapes crates/app/src/commands.rs sends and accepts.

export interface Verified {
  by: string;
  date: string;
  firmware: string;
}

export interface PrinterView {
  id: string;
  name: string;
  photo: string | null;
  verified: Verified | null;
  /** Found only by its USB id: it cannot be reached by typing an address. */
  usb_only: boolean;
  /** Where this model shows its network address, for the manual address step. */
  address_hint: string | null;
}

export type CandidateStatus = "ready" | "choose" | "unsupported" | "no_answer";

/** How the installer reaches a candidate; a USB one's `address` is its serial port. */
export type Connection = "network" | "usb";

export interface CandidateView {
  key: string;
  address: string;
  connection: Connection;
  name: string;
  /** The first of `photos`. */
  photo: string | null;
  /** Pictures to try in turn: the detected model's, then the matched printer's. */
  photos: string[];
  /** The model HelixScreen's printer database names it, when detection is sure. */
  model: string | null;
  printer_id: string | null;
  status: CandidateStatus;
  answered: boolean;
  helix_version: string | null;
  /** What an update of the installed HelixScreen would take; `null` when its release lists
   * could not be read. */
  helix_offer: { newest: string; newer: boolean } | null;
  /** The name the printer's own system goes by, as it reports it. */
  host_name: string | null;
  choices: PrinterView[];
  doc: string | null;
  reason: string | null;
  /** "Remove HelixScreen" is offered, and what it puts back when the printer list says. */
  remove: {
    restores_to: string | null;
    /** It only shows the other screen again; HelixScreen stays installed. */
    keeps_installed: boolean;
  } | null;
  /** "Restore from a backup" is offered. */
  restore_backup: boolean;
  /** "Back up this printer" is offered. */
  backup: boolean;
}

/** A run that is not an install or update. */
export type Task = "remove" | "restore_backup" | "backup";

/** What a run does. */
export type RunTask = "install" | "update" | "switch_back" | Task;

export type Part = "database" | "config" | "gcodes";
export type BackupTarget = "computer" | "printer";
export type BackupScope = "all" | "database_and_config";

export interface BackupPart {
  part: Part;
  files: number;
  bytes: number;
}

/** Room for a backup in one place; the engine decides what fits. */
export interface BackupRoom {
  location: string;
  free_bytes: number | null;
  need_all: number;
  need_small: number;
  fits_all: boolean;
  fits_small: boolean;
}

/** A finished backup kept on the printer, as its card lists it. */
export interface KeptBackup {
  /** The folder on the printer. */
  path: string;
  bytes: number;
  created_unix: number;
  parts: Part[];
  /** False when the app holds no SSH login to this printer, which a delete needs. */
  can_delete: boolean;
}

export interface BackupOption {
  value: string;
  printer_name: string;
  /** The name the printer's own system went by when the backup was taken. */
  host_name: string | null;
  /** The address the backup was taken from. */
  address: string;
  created_unix: number;
  /** Size, place and contents, said under the title. */
  detail: string;
  /** Set when the backup looks like it is of another printer: says why. */
  other_printer: string | null;
}

export interface BackupPrompt {
  parts: BackupPart[];
  computer: BackupRoom;
  /** Null when a backup cannot go on the printer; `printer_note` says why when it can tell. */
  printer: BackupRoom | null;
  printer_note: string | null;
  /** Why the last choice was refused, with its numbers. */
  short: string | null;
}

export interface AppInfo {
  version: string;
  /** The OS the app runs on: `macos`, `windows` or `linux`. */
  platform: string;
  image_base: string | null;
}

export interface Choice {
  value: string;
  label: string;
  image?: string | null;
  /** What choosing it does, in smaller type. */
  detail?: string;
}

export interface Drive {
  id: string;
  label: string;
  mount: string;
  fs: string;
  size_bytes: number;
  free_bytes: number;
  removable: boolean;
  system: boolean;
}

export type Prompt =
  | { prompt: "info"; text: string; image: string | null }
  | { prompt: "user_action"; text: string; image: string | null }
  /** The installer is about to act (open a USB port); `button` lets it go ahead. */
  | { prompt: "confirm"; text: string; button: string; doc?: string; warn?: boolean; heading?: string }
  | { prompt: "ask"; question: string; detail?: string; choices: Choice[] }
  | {
      prompt: "login";
      user_hint: string | null;
      password_hint: string | null;
      /** Which login this printer means. */
      login_help?: string;
      /** This computer has an SSH key or agent the installer can sign in with. */
      has_ssh_key: boolean;
      /** A key file needs its passphrase before it can be used. */
      key_locked: boolean;
    }
  | { prompt: "sudo_password"; user: string; refused: boolean }
  | { prompt: "choose_drive"; drives: Drive[]; needed_bytes: number; message: string | null }
  | { prompt: "ambiguous"; candidates: string[] }
  | ({ prompt: "backup" } & BackupPrompt)
  /** Which backup a restore writes back, newest first; answered with a choice of `value`. */
  | { prompt: "choose_backup"; backups: BackupOption[] };

export type RunEvent =
  | ({ event: "need_input" } & Prompt)
  | {
      event: "progress";
      step: number;
      total: number;
      title: string;
      detail: string | null;
      fraction: number | null;
      /** What the run is busy with; every progress event the engine sends carries one. */
      busy?: Busy;
    }
  | { event: "done" }
  | { event: "refused"; doc: string; reason: string; cancelled: boolean }
  | { event: "failed"; committed: boolean; step: number; reason: string; help: string | null };

/** Why a run ended before its last step. */
export type DoneKind = "up_to_date" | "note";

export interface RunInfo {
  run_id: string;
  printer_name: string;
  address: string;
  step: number;
  total_steps: number;
  step_kind: string | null;
  /** How long the current step usually takes, when it is a wait with a known duration. */
  expected_s: number | null;
  committed: boolean;
  guide: string;
  /** Why a run that ended early is done ("1.1.0 is installed, and the newest ..."). */
  done_note: string | null;
  done_kind: DoneKind | null;
  /** The name the printer's own system goes by, as on its picker card. */
  host_name: string | null;
  /** The model the printer database named it on the card the run started from. */
  model: string | null;
  /** That card's pictures to try in turn, then the run's printer's own. */
  photos: string[];
  /** The version a finished update installed; null for a first install. */
  updated_to: string | null;
  /** Lines the finish screen adds about what the run kept for the user. */
  finish_notes: FinishNote[];
  /** Print files this run set aside on the printer and has not put back yet. */
  set_aside: { count: number; path: string } | null;
  task: RunTask;
  /** What a removal puts back in HelixScreen's place, from the printer list. */
  restores_to: string | null;
  /** A backup or restore has Moonraker stopped on the printer until it is started again. */
  moonraker_stopped: boolean;
  /** The command that starts Moonraker, once the installer failed to start it: the user may
   * run it by hand, then forget the stopped Moonraker. */
  moonraker_start_by_hand: string | null;
  /** The run has seen the printer come back from a restart it made. */
  restarted: boolean;
  /** The run has seen HelixScreen running on the printer. */
  running: boolean;
  /** The step checks something the user can put right, and says how. */
  fixable: boolean;
}

export interface FinishNote {
  step: number;
  text: string;
  /** Something did not go as planned and the user should look. */
  warn: boolean;
  /** A folder the line is about, shown on its own so it can be selected whole. */
  path?: string;
  /** `path` is on the printer: the run wrote it there. */
  on_printer?: boolean;
}

export interface AdvanceView {
  event: RunEvent;
  run: RunInfo;
}

export interface RunSummary {
  run_id: string;
  printer_name: string;
  model: string | null;
  host_name: string | null;
  address: string;
  step: number;
  total_steps: number | null;
  task: RunTask;
  committed: boolean;
  reason: string | null;
  /** A backup or restore left Moonraker stopped; continuing the run starts it again. */
  moonraker_stopped: boolean;
  moonraker_start_by_hand: string | null;
}

export type Input =
  | { input: "next" }
  | { input: "choice"; value: string }
  | { input: "login"; value: { user: string; password: string; passphrase?: string } }
  | { input: "sudo_password"; value: string }
  | { input: "drive"; value: string }
  | {
      input: "backup";
      value: { target: BackupTarget; folder: string | null; scope: BackupScope; skip: boolean };
    }
  | { input: "cancel" };

/** One stage of a run as the user sees it: several engine steps (sign in, probes, checks) can
 * make up one stage, and one step can pass through several. The engine decides the kind; the
 * UI words it (`STAGE_LABELS`). */
export type StageKind =
  | "connect"
  | "back_up"
  | "restore"
  | "download"
  | "send"
  | "check"
  | "install"
  | "update"
  | "remove"
  | "restart"
  | "start"
  | "wait"
  | "stick"
  | "flash";

export interface BusyStage {
  kind: StageKind;
  state: "done" | "current" | "to_come";
}

/** A measured amount: a bar is drawn only when the engine sends one. */
export interface BusyAmount {
  done: number;
  total: number;
  unit: "bytes" | "files" | "steps";
}

export interface Busy {
  stages: BusyStage[];
  /** What is happening now; null when the step has not said and the stage name is all there is. */
  doing: string | null;
  /** Why the stage takes as long as it does, under a heading that is only its name. */
  why?: string | null;
  /** The latest thing the printer reported doing. */
  activity: string | null;
  amount: BusyAmount | null;
  /** When the current stage began, in seconds since the epoch. */
  since_unix: number;
  /** How long the current stage usually takes, from timed runs on real printers. */
  usually_s: number | null;
  /** The printer is as the run found it, so the user may still stop the run. */
  can_stop: boolean;
  /** The user asked to stop, and the run ends at the next point where it can. */
  stopping: boolean;
}

/** How far a search for printers has got. */
export interface SearchView {
  stage: "looking" | "asking";
  addresses: number;
  tried: number;
  answered: number;
  asked: number;
  since_unix: number;
}
