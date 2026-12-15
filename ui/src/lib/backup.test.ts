// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it } from "vitest";
import {
  backupTitle,
  canSend,
  deleteQuestion,
  keptDeleteNote,
  keptLine,
  leftOutLine,
  refusalLine,
  roomLine,
  shortLine,
  startChoice,
} from "./backup";
import type { BackupPrompt, BackupRoom } from "./types";

const MB = 1_000_000;
const GB = 1000 * MB;

const room = (over: Partial<BackupRoom> = {}): BackupRoom => ({
  location: "/backups",
  free_bytes: 10 * GB,
  need_all: 1.6 * GB,
  need_small: 250 * MB,
  fits_all: true,
  fits_small: true,
  ...over,
});

const prompt = (over: Partial<BackupPrompt> = {}): BackupPrompt => ({
  parts: [
    { part: "database", files: 2, bytes: 48 * MB },
    { part: "config", files: 30, bytes: 2 * MB },
    { part: "gcodes", files: 112, bytes: 1.3 * GB },
  ],
  computer: room(),
  printer: room({ location: "/gcodes/.helix_backups" }),
  printer_note: null,
  short: null,
  ...over,
});

describe("where the backup screen starts", () => {
  it("is the whole printer on this computer when it fits", () => {
    expect(startChoice(prompt())).toEqual({ target: "computer", scope: "all" });
  });
  it("moves to the printer when only the printer has room for everything", () => {
    const p = prompt({ computer: room({ fits_all: false }) });
    expect(startChoice(p)).toEqual({ target: "printer", scope: "all" });
  });
  it("falls back to history, settings and config when nothing has room for everything", () => {
    const p = prompt({ computer: room({ fits_all: false }), printer: null });
    expect(startChoice(p)).toEqual({ target: "computer", scope: "database_and_config" });
  });
});

describe("a backup that does not fit", () => {
  it("is refused with both numbers", () => {
    const r = room({ free_bytes: 600 * MB, fits_all: false });
    expect(shortLine(r, "all", "computer")).toBe("This backup needs 1.6 GB; the folder has 600 MB free.");
    expect(shortLine(r, "database_and_config", "computer")).toBeNull();
  });
  it("cannot be sent, but skipping it explicitly can", () => {
    const p = prompt({ computer: room({ fits_all: false }), printer: null });
    expect(canSend(p, "computer", "all", false, "")).toBe(false);
    expect(canSend(p, "computer", "all", true, "")).toBe(true);
    expect(canSend(p, "printer", "database_and_config", false, "")).toBe(false);
  });
  it("in another folder is left to the installer to measure", () => {
    const p = prompt({ computer: room({ fits_all: false }) });
    expect(canSend(p, "computer", "all", false, "/mnt/big")).toBe(true);
  });
});

describe("the backup screen's lines", () => {
  it("names what a smaller backup leaves out and its size", () => {
    expect(leftOutLine(prompt().parts)).toBe("Leaves out print files (1.3 GB).");
    expect(leftOutLine(prompt().parts.filter((p) => p.part !== "gcodes"))).toBeNull();
  });
  it("shows what the chosen backup needs against what is free", () => {
    expect(roomLine(room(), "database_and_config")).toBe("Needs 250 MB, 10 GB free");
    expect(roomLine(room({ free_bytes: null }), "all")).toBe("Needs 1.6 GB, free space unknown");
  });
});

describe("the installer's refusal of the last choice", () => {
  const refused = "This backup needs 1.6 GB; the folder has 600 MB free";
  const short = prompt({ computer: room({ free_bytes: 600 * MB, fits_all: false }), short: refused });
  it("gives way to the screen's own lines wherever the prompt measured the choice", () => {
    expect(refusalLine(short, "computer", "")).toBeNull();
    expect(refusalLine(short, "printer", "")).toBeNull();
  });
  it("shows for a folder the prompt did not measure", () => {
    expect(refusalLine(short, "computer", "/mnt/small")).toBe(refused);
    expect(refusalLine(short, "computer", "/backups")).toBeNull();
  });
  it("shows when the printer can no longer take one", () => {
    const p = prompt({ printer: null, short: "The printer has no room for a backup now" });
    expect(refusalLine(p, "printer", "")).toBe("The printer has no room for a backup now");
  });
  it("is absent when nothing was refused", () => {
    expect(refusalLine(prompt(), "computer", "/mnt/small")).toBeNull();
  });
});

describe("a backup on the restore screen", () => {
  const b = { printer_name: "QIDI Q2", host_name: "q2-box", address: "192.168.1.50", created_unix: 1797102120 };
  it("is titled with the printer, where it came from and the local date and time it was taken", () => {
    expect(backupTitle(b, "America/New_York")).toBe("QIDI Q2 (q2-box at 192.168.1.50), Dec 12, 2026, 2:02 PM");
    expect(backupTitle(b, "Europe/Lisbon")).toBe("QIDI Q2 (q2-box at 192.168.1.50), Dec 12, 2026, 7:02 PM");
  });
  it("names the address alone when the printer gave no name", () => {
    expect(backupTitle({ ...b, host_name: null }, "Europe/Lisbon")).toBe("QIDI Q2 (192.168.1.50), Dec 12, 2026, 7:02 PM");
  });
});

describe("a backup kept on the printer, on its card", () => {
  const kept = {
    path: "/home/mks/printer_data/gcodes/.helix_backups/qidi-20261215T112958Z",
    bytes: 1.6 * GB,
    created_unix: 1_797_334_198,
    parts: ["database", "config"] as const,
    can_delete: true,
  };
  it("is listed by when it was taken, in local time, and its size", () => {
    expect(keptLine({ ...kept, parts: [...kept.parts] }, "UTC")).toBe("Dec 15, 2026, 11:29 AM, 1.6 GB");
  });
  it("is deleted only after a question that gives its size", () => {
    expect(deleteQuestion({ ...kept, parts: [...kept.parts] })).toBe(
      "Delete this backup from the printer? It frees 1.6 GB, and it can't be undone.",
    );
  });
  it("says why it cannot be deleted when the app has no SSH login, and says nothing otherwise", () => {
    const k = { ...kept, parts: [...kept.parts] };
    expect(keptDeleteNote([k])).toBeNull();
    expect(keptDeleteNote([k, { ...k, can_delete: false }])).toMatch(/no SSH login/);
  });
});
