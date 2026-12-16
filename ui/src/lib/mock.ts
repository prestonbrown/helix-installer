// SPDX-License-Identifier: GPL-3.0-or-later
// Development only: answers the Tauri commands in a plain browser so each screen can be seen
// and captured without the Rust side. Loaded by main.ts in `vite --mode mock` and nowhere else.
// `?screen=<name>` picks what the install shows after the first printer's button is pressed.
// `?list=staging` lists the printers of `manifest/staging.json` instead of the stand-ins, and
// manifest images (served from `manifest/` in this mode) load as the app loads them.
import { setHandler } from "./mock-core";
import type {
  Busy,
  BusyStage,
  AdvanceView,
  CandidateView,
  KeptBackup,
  PrinterView,
  RunEvent,
  RunInfo,
  RunSummary,
} from "./types";

/** A drawn stand-in for a manifest picture, labelled so a screenshot shows where it sits. */
function picture(label: string, w = 480, h = 270, hue = 210): string {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">
<rect width="${w}" height="${h}" fill="hsl(${hue} 30% 22%)"/>
<rect x="${w * 0.08}" y="${h * 0.12}" width="${w * 0.84}" height="${h * 0.76}" rx="10" fill="hsl(${hue} 25% 32%)"/>
<text x="50%" y="52%" fill="#e8edf2" font-family="sans-serif" font-size="${Math.round(h / 11)}" text-anchor="middle">${label}</text>
</svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

const printers: PrinterView[] = [
  {
    id: "k1",
    name: "Creality K1",
    photo: picture("K1", 200, 200, 200),
    verified: { by: "helixscreen", date: "2026-10-01", firmware: "1.3.3.46" },
    usb_only: false,
    address_hint: "On the printer's screen, open Settings, then Network.",
  },
  {
    id: "k2",
    name: "Creality K2",
    photo: picture("K2", 200, 200, 20),
    verified: null,
    usb_only: false,
    address_hint: "On the printer's screen, open Settings, then Network.",
  },
  {
    id: "ad5m",
    name: "FlashForge Adventurer 5M",
    photo: picture("AD5M", 200, 200, 150),
    verified: { by: "community", date: "", firmware: "" },
    usb_only: false,
    address_hint: "On the printer's screen, open Settings, then About.",
  },
  { id: "ad5x", name: "FlashForge Adventurer 5X", photo: "img/missing-ad5x.jpg", verified: null, usb_only: false, address_hint: null },
  {
    id: "q2",
    name: "QIDI Q2",
    photo: picture("Q2", 200, 200, 280),
    verified: { by: "helixscreen", date: "", firmware: "1.0.4" },
    usb_only: false,
    address_hint: null,
  },
  { id: "pi", name: "Raspberry Pi with Klipper", photo: null, verified: null, usb_only: false, address_hint: null },
];

const found: CandidateView[] = [
  {
    key: "SN-K1",
    address: "192.168.1.50",
    connection: "network",
    name: "Creality K1",
    photo: printers[0].photo,
    printer_id: "k1",
    status: "ready",
    answered: true,
    helix_version: null,
    helix_offer: null,
    host_name: "k1-printer",
    choices: [],
    doc: null,
    reason: null,
    remove: null,
    restore_backup: false,
    backup: false,
  },
  {
    key: "SN-Q2",
    address: "192.168.1.61",
    connection: "network",
    name: "QIDI Q2",
    photo: printers[4].photo,
    printer_id: "q2",
    status: "ready",
    answered: true,
    helix_version: "1.0.3",
    helix_offer: { newest: "1.1.2", newer: true },
    host_name: "linaro-alip",
    choices: [],
    doc: null,
    reason: null,
    remove: { restores_to: "QIDI's own screen" },
    restore_backup: true,
    backup: true,
  },
  {
    key: "192.168.1.77",
    address: "192.168.1.77",
    connection: "network",
    name: "Ender-3 V3",
    photo: null,
    printer_id: null,
    status: "unsupported",
    answered: true,
    helix_version: null,
    helix_offer: null,
    host_name: null,
    choices: [],
    doc: "https://helixscreen.org/installation/",
    reason: "printer not recognized",
    remove: null,
    restore_backup: false,
    backup: false,
  },
  {
    key: "/dev/ttyUSB0",
    address: "/dev/ttyUSB0",
    connection: "usb",
    name: "BTT K-Touch",
    photo: null,
    printer_id: "ktouch",
    status: "ready",
    answered: true,
    helix_version: null,
    helix_offer: null,
    host_name: null,
    choices: [],
    doc: null,
    reason: null,
    remove: null,
    restore_backup: false,
    backup: false,
  },
  {
    key: "SN-V0",
    address: "192.168.1.64",
    connection: "network",
    name: "Raspberry Pi with Klipper",
    photo: null,
    printer_id: "pi",
    status: "ready",
    answered: true,
    helix_version: "1.1.2",
    helix_offer: { newest: "1.1.2", newer: false },
    host_name: "voron-v0",
    choices: [],
    doc: null,
    reason: null,
    remove: { restores_to: null },
    restore_backup: true,
    backup: true,
  },
];

const forgex: CandidateView = {
  key: "192.168.1.70",
  address: "192.168.1.70",
  connection: "network",
  name: "FlashForge Adventurer 5X with Forge-X",
  photo: null,
  printer_id: "ad5x_forgex",
  status: "unsupported",
  answered: true,
  helix_version: null,
  helix_offer: null,
  host_name: "ad5x",
  choices: [],
  doc: "https://helixscreen.org/guide/install-ad5x/",
  reason: "this installer cannot put HelixScreen on a FlashForge Adventurer 5X with Forge-X",
  remove: null,
  restore_backup: false,
  backup: false,
};

const silent: CandidateView = {
  key: "192.168.1.88",
  address: "192.168.1.88",
  connection: "network",
  name: "Unknown printer",
  photo: null,
  printer_id: null,
  status: "no_answer",
  answered: false,
  helix_version: null,
  helix_offer: null,
  host_name: null,
  choices: [],
  doc: null,
  reason: null,
  remove: null,
  restore_backup: false,
  backup: false,
};

/** Printers the installer turns away, one per guide section it can send the user to. */
const turnedAway: CandidateView[] = [
  ["snapmaker-u1", "Snapmaker U1", "192.168.1.71"],
  ["elegoo-neptune-4", "Elegoo Neptune 4", "192.168.1.72"],
  ["flashforge-creator-5", "FlashForge Creator 5", "192.168.1.73"],
].map(([anchor, name, address]) => ({
  ...forgex,
  key: address,
  address,
  name,
  host_name: null,
  doc: `https://helixscreen.org/guide/easy-installer-unsupported/#${anchor}`,
  reason: `${name} has no recipe`,
}));

/** The picker as it looks with the repo's real printer pictures (`?screen=picker_photos`). A
 * Forge-X printer that already runs HelixScreen shows its version like any other installed one. */
const withPhotos: CandidateView[] = [
  { ...found[0], photo: "printers/creality-k1.png" },
  { ...found[1], photo: "printers/qidi-q2.png" },
  {
    ...forgex,
    photo: "printers/flashforge-adventurer-5x.png",
    status: "ready",
    helix_version: "1.2.0-alpha.11",
    helix_offer: null,
    doc: null,
    reason: null,
  },
  found[3],
];

const klipperHost = {
  printer_name: "Raspberry Pi with Klipper",
  address: "192.168.1.163",
  host_name: "helixpi",
  guide: "https://helixscreen.org/installation/",
};

const ktouchRun = {
  printer_name: "BTT K-Touch",
  address: "/dev/ttyUSB0",
  host_name: null,
  guide: "https://helixscreen.org/1.1/guide/install-esp32/",
};

const run = (over: Partial<RunInfo> = {}): RunInfo => ({
  run_id: "run-mock",
  printer_name: "Creality K1",
  address: "192.168.1.50",
  step: 2,
  total_steps: 9,
  step_kind: "info",
  expected_s: null,
  committed: false,
  guide: "https://helixscreen.org/guide/install-k1/",
  done_note: null,
  done_kind: null,
  host_name: "k1-printer",
  updated_to: null,
  finish_notes: [],
  set_aside: null,
  task: "install",
  restores_to: null,
  moonraker_stopped: false,
  moonraker_start_by_hand: null,
  restarted: false,
  ...over,
});

const MB = 1000 * 1000;

const GB = 1000 * MB;

const q2Run = {
  printer_name: "QIDI Q2",
  address: "192.168.1.61",
  host_name: "linaro-alip",
  guide: "https://helixscreen.org/guide/install-qidi/",
};

const backupParts = [
  { part: "database" as const, files: 2, bytes: 48 * MB },
  { part: "config" as const, files: 37, bytes: 2 * MB },
  { part: "gcodes" as const, files: 112, bytes: 1.3 * GB },
];

const computerRoom = {
  location: "/home/sam/.local/share/helixscreen-installer/backups",
  free_bytes: 212 * GB,
  need_all: 1.64 * GB,
  need_small: 80 * MB,
  fits_all: true,
  fits_small: true,
};

const printerRoom = {
  location: "/home/mks/printer_data/gcodes/.helix_backups",
  free_bytes: 5.1 * GB,
  need_all: 1.64 * GB,
  need_small: 80 * MB,
  fits_all: true,
  fits_small: true,
};

const screens: Record<string, { event: RunEvent; run: RunInfo }> = {
  backup: {
    event: {
      event: "need_input",
      prompt: "backup",
      parts: backupParts,
      computer: computerRoom,
      printer: printerRoom,
      printer_note: null,
      short: null,
    },
    run: run({ ...q2Run, step: 2, total_steps: 6, step_kind: "backup", task: "remove" }),
  },
  backup_short: {
    event: {
      event: "need_input",
      prompt: "backup",
      parts: backupParts,
      computer: { ...computerRoom, free_bytes: 600 * MB, fits_all: false },
      printer: { ...printerRoom, free_bytes: 900 * MB, fits_all: false },
      printer_note: null,
      short: "This backup needs 1.6 GB; the folder has 600 MB free",
    },
    run: run({ ...q2Run, step: 2, total_steps: 6, step_kind: "backup", task: "remove" }),
  },
  backup_wipe: {
    event: {
      event: "need_input",
      prompt: "backup",
      parts: backupParts,
      computer: computerRoom,
      printer: null,
      printer_note: "the removal resets the printer, which would erase a backup kept there",
      short: null,
    },
    run: run({ ...q2Run, step: 2, total_steps: 6, step_kind: "backup", task: "remove" }),
  },
  backup_only: {
    event: {
      event: "need_input",
      prompt: "backup",
      parts: backupParts,
      computer: computerRoom,
      printer: printerRoom,
      printer_note: null,
      short: null,
    },
    run: run({ ...q2Run, step: 1, total_steps: 2, step_kind: "backup", task: "backup" }),
  },
  backed_up: {
    event: { event: "done" },
    run: run({
      ...q2Run,
      step: 2,
      total_steps: 2,
      step_kind: null,
      task: "backup",
      finish_notes: [
        {
          step: 1,
          text: "A backup of the print history and settings, printer config and print files is in this folder",
          warn: false,
          path: "/home/sam/.local/share/helixscreen-installer/backups/q2-20261213T014200Z",
        },
      ],
    }),
  },
  backed_up_printer: {
    event: { event: "done" },
    run: run({
      ...q2Run,
      step: 2,
      total_steps: 2,
      step_kind: null,
      task: "backup",
      finish_notes: [
        {
          step: 1,
          text: "A backup of the print history and settings and printer config is in this folder on your printer",
          warn: false,
          path: "/home/mks/printer_data/gcodes/.helix_backups/qidi-20261215T112958Z",
          on_printer: true,
        },
      ],
    }),
  },
  restore_choose: {
    event: {
      event: "need_input",
      prompt: "choose_backup",
      backups: [
        {
          value: "backup-0",
          printer_name: "QIDI Q2",
          host_name: "q2-box",
          address: "192.168.1.50",
          created_unix: 1797102120,
          detail: "1.4 GB on this computer: print history and settings, printer config and print files",
          other_printer: null,
        },
        {
          value: "backup-1",
          printer_name: "QIDI Q2",
          host_name: "q2-old",
          address: "192.168.1.61",
          created_unix: 1796309600,
          detail: "50 MB on the printer: print history and settings and printer config",
          other_printer: "Taken from q2-old at 192.168.1.61, not this printer (q2-box at 192.168.1.50). Check it is the right one.",
        },
      ],
    },
    run: run({ ...q2Run, step: 1, total_steps: 2, step_kind: "restore_backup", task: "restore_backup" }),
  },
  restore_conflict: {
    event: {
      event: "need_input",
      prompt: "ask",
      question:
        "2 files on the printer are newer than in the backup: printer.cfg, macros.cfg. Keep the printer's copies?",
      choices: [
        { value: "keep_newer", label: "Keep the printer's newer files" },
        { value: "replace_newer", label: "Replace them with the backup" },
      ],
    },
    run: run({ ...q2Run, step: 1, total_steps: 2, step_kind: "restore_backup", task: "restore_backup" }),
  },
  restore_progress: {
    event: {
      event: "progress",
      step: 1,
      total: 2,
      title: "Restoring your backup",
      detail: "37 of 151 files, 50 MB of 1.3 GB",
      fraction: 0.04,
    },
    run: run({ ...q2Run, step: 1, total_steps: 2, step_kind: "restore_backup", committed: true, task: "restore_backup" }),
  },
  moonraker_held: {
    event: {
      event: "failed",
      committed: true,
      step: 1,
      reason: "Moonraker did not start again: the printer did not answer",
      help: null,
    },
    run: run({
      ...q2Run,
      step: 1,
      total_steps: 2,
      step_kind: "restore_backup",
      committed: true,
      task: "restore_backup",
      moonraker_start_by_hand: "sudo systemctl start moonraker",
    }),
  },
  restored_printer: {
    event: { event: "done" },
    run: run({
      ...q2Run,
      step: 2,
      total_steps: 2,
      step_kind: null,
      committed: true,
      task: "restore_backup",
      finish_notes: [
        { step: 1, text: "The backup was written back: 151 files", warn: false },
        { step: 1, text: "The backup on your printer was deleted to free up its space", warn: false },
        {
          step: 1,
          text: "A copy of it is still on this computer, in this folder",
          warn: false,
          path: "/home/sam/.local/share/helixscreen-installer/backups/qidi-20261215T112958Z",
        },
      ],
    }),
  },
  removed: {
    event: { event: "done" },
    run: run({
      ...q2Run,
      step: 6,
      total_steps: 6,
      step_kind: null,
      committed: true,
      task: "remove",
      restores_to: "QIDI's own screen",
      finish_notes: [
        {
          step: 2,
          text: "A backup of the print history and settings, printer config and print files is in this folder",
          warn: false,
          path: "/home/sam/.local/share/helixscreen-installer/backups/q2-20261212T190200Z",
        },
      ],
    }),
  },
  removed_restarted: {
    event: { event: "done" },
    run: run({
      printer_name: "FlashForge Adventurer 5M Pro",
      address: "192.168.1.67",
      host_name: "ad5m",
      step: 6,
      total_steps: 6,
      step_kind: null,
      committed: true,
      task: "remove",
      restores_to: "the stock FlashForge screen",
      restarted: true,
      finish_notes: [
        {
          step: 2,
          text: "A backup of the print history and settings and printer config is in this folder",
          warn: false,
          path: "/home/sam/.local/share/helixscreen-installer/backups/ad5m-20261215T113918Z",
        },
      ],
    }),
  },
  confirm: {
    event: {
      event: "need_input",
      prompt: "confirm",
      text: "The BTT K-Touch is plugged in at /dev/ttyUSB0. The installer will now connect to it, which restarts it. If /dev/ttyUSB0 is some other device, unplug it or stop here.",
      button: "Continue",
    },
    run: run({ ...ktouchRun, step: 0, total_steps: 6, step_kind: "probe" }),
  },
  warn: {
    event: {
      event: "need_input",
      prompt: "confirm",
      text: "Firmware 3.1.5 can be missing the printer's configuration files: FlashForge's own 3.1.5 image does not include them, so a printer that was reset or wiped and then given that image has none, and Forge-X will not work on it. If this printer prints normally now, it has them and you can continue. If you are not sure, stop and flash FlashForge's Factory image first, then run the installer again.",
      button: "Continue anyway",
      doc: "https://github.com/DrA1ex/ff5m/blob/main/docs/UNINSTALL.md#flashing-factory-firmware",
      warn: true,
    },
    run: run({ printer_name: "FlashForge Adventurer 5M", address: "192.168.1.62", host_name: "ad5m", step: 3, total_steps: 17, step_kind: "require" }),
  },
  info: {
    event: {
      event: "need_input",
      prompt: "info",
      text: "Restoring your K1 to its original software later needs a factory reset.\n\nThe installer will now root your printer and install HelixScreen. This takes about 15 minutes.",
      image: picture("K1 settings screen"),
    },
    run: run({ step: 1 }),
  },
  user_action: {
    event: {
      event: "need_input",
      prompt: "user_action",
      text: "On the printer's screen, open Settings, then General, and turn on Root account. Wait for the printer to show the root password, then come back here.",
      image: picture("Settings > General > Root account"),
    },
    run: run({ step: 2, step_kind: "user_action" }),
  },
  ask: {
    event: {
      event: "need_input",
      prompt: "ask",
      question: "What version does the About screen show?",
      choices: [
        { value: "1.1", label: "1.1.x", image: picture("About: 1.1.2", 320, 180, 200) },
        { value: "1.2", label: "1.2.x", image: picture("About: 1.2.3", 320, 180, 160) },
        { value: "3.0", label: "3.0 or newer", image: picture("About: 3.0.9", 320, 180, 30) },
        { value: "unsure", label: "I can't find it", image: null },
      ],
    },
    run: run({ printer_name: "FlashForge Adventurer 5X", host_name: "ad5x", step: 1, total_steps: 8, step_kind: "ask" }),
  },
  login_key: {
    event: {
      event: "need_input",
      prompt: "login",
      user_hint: "pi",
      password_hint: null,
      has_ssh_key: true,
      key_locked: false,
    },
    run: run({ ...klipperHost, step: 0, total_steps: 4, step_kind: "ssh_login" }),
  },
  login: {
    event: {
      event: "need_input",
      prompt: "login",
      user_hint: "root",
      password_hint: null,
      has_ssh_key: true,
      key_locked: true,
    },
    run: run({ step: 3, step_kind: "ssh_login" }),
  },
  sudo: {
    event: { event: "need_input", prompt: "sudo_password", user: "pi", refused: false },
    run: run({ ...klipperHost, step: 2, total_steps: 4, step_kind: "helix_install" }),
  },
  k1_user_action: {
    event: {
      event: "need_input",
      prompt: "user_action",
      text: "Turn on root access: on the printer's screen open Settings, then Root account information. Read the notice, wait for the countdown, then press OK. Then press I've done this.",
      image: "k1/root-account.png",
    },
    run: run({ printer_name: "Creality K1 / K1C / K1 Max", step: 4, total_steps: 21, step_kind: "user_action" }),
  },
  ktouch_blank: {
    event: {
      event: "failed",
      committed: true,
      step: 4,
      reason:
        "the BTT K-Touch disconnected while it was being written; the BTT K-Touch was erased for the install and is blank until a flash completes",
      help: "The BTT K-Touch shows nothing and will not start until a flash completes. Keep it plugged in (plug it back in if it came loose) and choose Try this step again to write it.",
    },
    run: run({ ...ktouchRun, step: 4, total_steps: 6, step_kind: "serial_flash", committed: true }),
  },
  ktouch_done: {
    event: { event: "done" },
    run: run({
      ...ktouchRun,
      step: 4,
      total_steps: 4,
      step_kind: null,
      committed: true,
      done_note: "the BTT K-Touch restarted running HelixScreen v1.1.0-beta.10, and its WiFi and settings were kept",
      done_kind: "note",
      updated_to: "v1.1.0-beta.10",
    }),
  },
  drive: {
    event: {
      event: "need_input",
      prompt: "choose_drive",
      needed_bytes: 312 * MB,
      message: null,
      drives: [
        {
          id: "sdb1",
          label: "SanDisk Ultra",
          mount: "/media/me/SANDISK",
          fs: "vfat",
          size_bytes: 16_000 * MB,
          free_bytes: 15_200 * MB,
          removable: true,
          system: false,
        },
        {
          id: "sdc1",
          label: "USB DISK",
          mount: "/media/me/USB",
          fs: "vfat",
          size_bytes: 8_000 * MB,
          free_bytes: 2_100 * MB,
          removable: true,
          system: false,
        },
      ],
    },
    run: run({ printer_name: "FlashForge Adventurer 5M", step: 4, total_steps: 10, step_kind: "write_stick" }),
  },
  drive_empty: {
    event: {
      event: "need_input",
      prompt: "choose_drive",
      needed_bytes: 312 * MB,
      drives: [],
      message: "No USB stick found. Plug one in (FAT32). Built-in SD card readers are not offered.",
    },
    run: run({ printer_name: "FlashForge Adventurer 5M", step: 4, total_steps: 10, step_kind: "write_stick" }),
  },
  progress_wait: {
    event: {
      event: "progress",
      step: 8,
      total: 9,
      title: "Forge-X starts HelixScreen when the printer boots, so the printer is restarting now. Do not power off the printer.",
      detail: null,
      fraction: null,
    },
    run: run({
      printer_name: "FlashForge Adventurer 5M",
      address: "192.168.1.62",
      host_name: "ad5m",
      step: 8,
      step_kind: "wait_for",
      expected_s: 240,
      committed: true,
    }),
  },
  ...busyProto(),
  progress: {
    event: {
      event: "progress",
      step: 7,
      total: 9,
      title: "Installing HelixScreen",
      detail: "Step 3 of 6: Copying files to the printer",
      fraction: 0.42,
    },
    run: run({ step: 7, step_kind: "helix_install", committed: true }),
  },
  done: { event: { event: "done" }, run: run({ step: 9, step_kind: null, committed: true }) },
  done_kept: {
    event: { event: "done" },
    run: run({
      step: 9,
      step_kind: null,
      committed: true,
      finish_notes: [
        {
          step: 21,
          text: 'your 3 print files from before the install were kept: they are in the folder "From Creality firmware"',
          warn: false,
        },
      ],
    }),
  },
  done_kept_short: {
    event: { event: "done" },
    run: run({
      step: 9,
      step_kind: null,
      committed: true,
      finish_notes: [
        {
          step: 21,
          text: 'the installer set aside 3 print files before the install, and only 2 reached the folder "From Creality firmware". The rest are still on the printer in /usr/data/printer_data/gcodes/.helix-kept',
          warn: true,
        },
      ],
    }),
  },
  up_to_date: {
    event: { event: "done" },
    run: run({
      step: 9,
      step_kind: null,
      done_note: "1.1.0-beta.9 is installed, and the newest beta release is 1.1.0-beta.9",
      done_kind: "up_to_date",
    }),
  },
  refused_forgex: {
    event: {
      event: "refused",
      doc: "https://helixscreen.org/guide/install-ad5x/",
      reason: "this installer cannot put HelixScreen on a FlashForge Adventurer 5X with Forge-X",
      cancelled: false,
    },
    run: run({
      printer_name: "FlashForge Adventurer 5X",
      address: "192.168.1.70",
      host_name: "ad5x",
      step: 1,
      total_steps: 16,
      step_kind: "probe",
      guide: "https://helixscreen.org/guide/install-ad5x/",
    }),
  },
  refused: {
    event: {
      event: "refused",
      doc: "https://helixscreen.org/guide/install-k1/",
      reason: "K1 firmware 1.2.9.15 is older than the 1.3.3.5 this install needs",
      cancelled: false,
    },
    run: run({ step: 4, step_kind: "require" }),
  },
  failed: {
    event: {
      event: "failed",
      committed: false,
      step: 5,
      reason: "could not download Simple AF: timed out",
      help: null,
    },
    run: run({ step: 5, step_kind: "download" }),
  },
  recovery: {
    event: {
      event: "failed",
      committed: true,
      step: 7,
      reason: "install.sh step 4 of 6 failed: could not start helixscreen.service",
      help: "https://helixscreen.org/guide/install-k1/",
    },
    run: run({ step: 7, step_kind: "helix_install", committed: true }),
  },
  recovery_remove: {
    event: {
      event: "failed",
      committed: true,
      step: 3,
      reason: "the uninstaller stopped: could not remove /usr/data/helixscreen",
      help: "https://helixscreen.org/guide/install-k1/",
    },
    run: run({ step: 3, total_steps: 7, step_kind: "helix_install", committed: true, task: "remove" }),
  },
  recovery_kept: {
    event: {
      event: "failed",
      committed: true,
      step: 16,
      reason: "the command failed (exit 1): FATAL: could not update /usr/data/pellcorp (git pull failed)",
      help: "https://helixscreen.org/guide/install-k1/",
    },
    run: run({
      step: 16,
      total_steps: 26,
      step_kind: "ssh_run",
      committed: true,
      set_aside: { count: 3, path: "/usr/data/printer_data/gcodes/.helix-kept" },
    }),
  },
};

let unfinished: RunSummary[] = [
  {
    run_id: "run-mock",
    printer_name: "Creality K1",
    address: "192.168.1.50",
    step: 5,
    total_steps: 9,
    task: "install",
    committed: true,
    reason: "the printer stopped answering",
    moonraker_stopped: false,
    moonraker_start_by_hand: null,
  },
  {
    run_id: "run-mock-2",
    printer_name: "FlashForge Adventurer 5M",
    address: "192.168.1.62",
    step: 3,
    total_steps: 10,
    task: "remove",
    committed: false,
    reason: "the printer stopped answering",
    moonraker_stopped: false,
    moonraker_start_by_hand: null,
  },
];

const BUNDLE = `HelixScreen installer support bundle
run: run-mock
printer: k1
recipe: k1_stock
host: <ip>
status: Failed { reason: "install.sh step 4 of 6 failed", help: None }
step: 7 committed: true
facts:
  model: "K1"
  serial: <serial>
log:
  [1760800000] step 0: info: done
  [1760800042] step 6: passed the point of no return
  [1760800400] step 7: failed: install.sh step 4 of 6 failed
`;

/** The printer list in `manifest/staging.json`, as the app's `printers` command gives it. */
async function stagingPrinters(): Promise<PrinterView[]> {
  const m = await (await fetch("/staging.json")).json();
  type Entry = Omit<PrinterView, "usb_only"> & { identify: Record<string, unknown>[] };
  return m.printers.map((p: Entry) => ({
    id: p.id,
    name: p.name,
    photo: p.photo ?? null,
    verified: p.verified ?? null,
    usb_only: p.identify.length > 0 && p.identify.every((r) => "usb" in r),
    address_hint: p.address_hint ?? null,
  }));
}

/** The backups kept on the QIDI's card in `?screen=picker_kept`. */
let keptOnQ2: KeptBackup[] = [
  {
    path: "/home/mks/printer_data/gcodes/.helix_backups/qidi-20261215T112958Z",
    bytes: 1.64 * GB,
    created_unix: 1797334198,
    parts: ["database", "config", "gcodes"],
    can_delete: true,
  },
  {
    path: "/home/mks/printer_data/gcodes/.helix_backups/qidi-20261201T090412Z",
    bytes: 52 * MB,
    created_unix: 1796115852,
    parts: ["database", "config"],
    can_delete: true,
  },
];

export function install(): void {
  const params = new URLSearchParams(location.search);
  const screen = params.get("screen") ?? "picker";
  const staging = params.get("list") === "staging";
  let advanced = false;
  setHandler((cmd, args) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (cmd) {
      case "pending_update":
        return null;
      case "app_info":
        return { version: "0.2.0", platform: params.get("os") ?? "linux", image_base: `${location.origin}/img/` };
      case "printers":
        if (screen === "no_list") {
          throw { kind: "no_printer_list", message: "manifest signature is not valid", doc: null };
        }
        return staging || screen === "picker_photos" ? stagingPrinters() : printers;
      case "discover": {
        const lists: Record<string, CandidateView[]> = {
          picker_forgex: [found[0], forgex, found[3]],
          picker_empty: [],
          picker_silent: [found[0], silent],
          picker_unsupported: turnedAway,
          picker_photos: withPhotos,
        };
        const list = lists[screen] ?? found;
        return new Promise((resolve) => setTimeout(() => resolve(list), 300));
      }
      case "unfinished_runs":
        return screen === "resume" ? unfinished : [];
      case "dismiss_run": {
        const r = unfinished.find((u) => u.run_id === a.runId);
        if (r?.committed) {
          throw { kind: "run_committed", message: "this run has already changed the printer", doc: null };
        }
        unfinished = unfinished.filter((u) => u.run_id !== a.runId);
        return null;
      }
      case "forget_moonraker": {
        const r = unfinished.find((u) => u.run_id === a.runId);
        if (!r?.committed) unfinished = unfinished.filter((u) => u.run_id !== a.runId);
        return !r?.committed;
      }
      case "add_manual_host":
        return { ...found[0], key: String(a.ip), address: String(a.ip) };
      case "search_network": {
        const text = String(a.text).trim();
        if (/^8\./.test(text) || text.endsWith("/16")) {
          throw { kind: "network_refused", message: "only a private network can be searched", doc: null };
        }
        if (!/^\d+\.\d+\.\d+\.(x|0\/\d+)$/i.test(text)) {
          throw { kind: "not_an_address", message: `not a network: "${text}"`, doc: null };
        }
        const list = text.startsWith("10.9.") ? [] : [found[0], forgex];
        return new Promise((resolve) => setTimeout(() => resolve(list), 300));
      }
      case "start_run": {
        // A typed address answers as a Creality K1: another model picked for it is refused.
        const typed = /^\d+\.\d+\.\d+\.\d+$/.test(String(a.candidateKey)) && !found.some((f) => f.key === a.candidateKey);
        if (typed && a.printerId && a.printerId !== found[0].printer_id) {
          const name = printers.find((p) => p.id === a.printerId)?.name ?? String(a.printerId);
          throw { kind: "unsupported", message: `this printer answers as a different model, not ${name}`, doc: null };
        }
        return "run-mock";
      }
      case "start_task":
        return "run-mock";
      case "advance": {
        // Continuing a saved run from the resume banner opens it where it failed.
        const s = screens[screen] ?? (screen === "resume" ? screens.recovery : screens.info);
        // A long step: the first answer is progress, the next never comes.
        if (s.event.event === "progress" && advanced) return new Promise(() => {});
        advanced = true;
        return { event: s.event, run: s.run } satisfies AdvanceView;
      }
      case "export_bundle":
        return BUNDLE;
      case "printer_backups":
        return screen === "picker_kept" && a.candidateKey === "SN-Q2" ? keptOnQ2 : [];
      case "delete_printer_backup":
        keptOnQ2 = keptOnQ2.filter((k) => k.path !== a.path);
        return keptOnQ2;
      case "record_printer":
        return JSON.stringify({ model: "K1", serial: "<serial>", has_moonraker: true });
      case "plugin:opener|open_url":
        return null;
      default:
        throw { kind: "unexpected", message: `mock has no ${cmd}`, doc: null };
    }
  });
}

/** PROTOTYPE screens for the busy view: a Creality K1C update at three points, with timings
 * from the lab runs (the K1 install itself 81-83 s over three runs; the AD5M restart wait
 * 68-69 s over four). */
function busyProto() {
  const k1c = run({ printer_name: "Creality K1C", step: 6, step_kind: "helix_install", committed: false });
  const stages = (current: number, kinds: BusyStage["kind"][]): BusyStage[] =>
    kinds.map((kind, i) => ({ kind, state: i < current ? "done" : i === current ? "current" : "to_come" }));
  const update: BusyStage["kind"][] = ["connect", "check", "download", "send", "install", "restart"];
  const at = (ago: number) => Math.floor(Date.now() / 1000) - ago;
  const ev = (busy: Busy) => ({ event: "progress" as const, step: 6, total: 8, title: busy.doing, detail: null, fraction: null, busy });
  return {
    busy_download: {
      event: ev({
        stages: stages(2, update),
        doing: "Downloading HelixScreen 1.1.3",
        activity: null,
        amount: { done: 18_400_000, total: 31_200_000, unit: "bytes" },
        since_unix: at(23),
        usually_s: null,
      }),
      run: k1c,
    },
    busy_install: {
      event: ev({
        stages: stages(4, update),
        doing: "Installing HelixScreen 1.1.3",
        activity: "Copying files to the printer",
        amount: { done: 3, total: 6, unit: "steps" },
        since_unix: at(41),
        usually_s: 82,
      }),
      run: { ...k1c, step: 7, committed: true },
    },
    busy_wait: {
      event: ev({
        stages: stages(6, ["connect", "check", "back_up", "download", "send", "install", "restart"]),
        doing: "Waiting for the printer to restart",
        activity: "Forge-X starts HelixScreen when the printer boots",
        amount: null,
        since_unix: at(47),
        usually_s: 68,
      }),
      run: run({ printer_name: "FlashForge Adventurer 5M", host_name: "ad5m", step: 8, step_kind: "wait_for", committed: true, expected_s: 68 }),
    },
  };
}
