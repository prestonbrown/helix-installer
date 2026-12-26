// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it } from "vitest";
import type { Busy, SearchView } from "./types";
import {
  STAGE_HEADINGS,
  STAGE_LABELS,
  amountText,
  answersAsList,
  busyHeading,
  busyWords,
  searchLine,
  aRun,
  clockText,
  confirmHeading,
  finishScreen,
  keepOnLabel,
  progressWarning,
  refusedHeading,
  retryAdvice,
  runNoun,
  runPurpose,
  sentence,
  setAsideText,
  stepLabel,
  stoppedHeading,
  stoppedState,
  unchangedLines,
  usuallyText,
  photoUrls,
} from "./text";

describe("a K-Touch flashed over USB", () => {
  it("names the step", () => {
    expect(stepLabel("serial_flash", true)).toBe("Writing HelixScreen to the screen");
  });
  it("must stay plugged in while it is written, not kept powered like a printer", () => {
    expect(keepOnLabel("serial_flash")).toBe("Do not unplug the K-Touch");
    expect(keepOnLabel("serial_flash")).toBe("Do not unplug the K-Touch");
    expect(retryAdvice("serial_flash")).toMatch(/plugged into this computer/);
  });
  it("says a half-written screen may not start and cannot be damaged", () => {
    const s = stoppedState("serial_flash");
    expect(s).toMatch(/may not start/);
    expect(s).toMatch(/cannot damage/);
  });
  it("leaves the printer wording for every other step", () => {
    expect(keepOnLabel("helix_install")).toBe("Do not turn off your printer");
    expect(keepOnLabel(null)).toBe("Do not turn off your printer");
    expect(retryAdvice("ssh_run")).toMatch(/switched on and connected to your network/);
  });
});

describe("before the point of no return", () => {
  it("calls the install step a check while nothing has changed", () => {
    expect(stepLabel("helix_install", false)).toBe("Checking your printer");
    expect(stepLabel("helix_install", true)).toBe("Installing HelixScreen");
  });
  it("labels every other step the same either side of it", () => {
    expect(stepLabel("ssh_login", false)).toBe("Connecting to your printer");
    expect(stepLabel("ssh_login", true)).toBe("Connecting to your printer");
    expect(stepLabel(null, false)).toBe("Installing");
  });
});

describe("the finish screen", () => {
  it("adds what the run kept after the install line, and shows a shortfall as a warning", () => {
    const s = finishScreen(null, null, "Creality K1", null, [
      { step: 21, text: 'your 3 print files from before the install were kept: they are in the folder "Kept"', warn: false },
      { step: 22, text: "only 2 came back", warn: true },
    ]);
    expect(s.lines[0]).toMatch(/Your Creality K1 may restart/);
    expect(s.lines[1]).toBe('Your 3 print files from before the install were kept: they are in the folder "Kept".');
    expect(s.warnings).toEqual(["Only 2 came back."]);
  });
  it("reads an up-to-date check as a success that changed nothing", () => {
    const s = finishScreen(
      "up_to_date",
      "1.1.0-beta.10 is installed, and the newest beta or stable release is 1.1.0-beta.10",
      "Klipper host",
    );
    expect(s.heading).toBe("HelixScreen is up to date");
    expect(s.lines).toEqual([
      "1.1.0-beta.10 is installed, and the newest beta or stable release is 1.1.0-beta.10.",
      "Nothing on your printer was changed.",
    ]);
  });
  it("says HelixScreen is installed after a real install", () => {
    const s = finishScreen(null, null, "Creality K1");
    expect(s.heading).toBe("HelixScreen is installed");
    expect(s.lines[0]).toMatch(/Your Creality K1 may restart/);
  });
  it("shows the note of an install that ended with something to check, never that nothing changed", () => {
    const s = finishScreen(
      "note",
      "HelixScreen 1.1.0 was written to the BTT K-Touch and checked, and it restarted, but the installer could not read its version back: check its screen shows HelixScreen",
      "BTT K-Touch",
    );
    expect(s.heading).toBe("HelixScreen is installed");
    expect(s.lines.join(" ")).not.toMatch(/Nothing on your printer was changed/);
    expect(s.lines[0]).toMatch(/^HelixScreen 1\.1\.0 was written/);
  });
});

describe("the finish screen of an install that saw HelixScreen running", () => {
  it("says so, never that the printer may restart", () => {
    const s = finishScreen(null, null, "Creality K1C", null, [], "install", null, false, true);
    expect(s.lines).toEqual(["HelixScreen is running on your Creality K1C. You can use its screen now."]);
  });
  it("gives each paragraph of a note its own line", () => {
    const s = finishScreen("note", "it runs.\n\nif it asks: join", "K-Touch");
    expect(s.lines).toEqual(["It runs.", "If it asks: join."]);
  });
});

describe("a removal that leaves HelixScreen installed", () => {
  it("never says HelixScreen is removed", () => {
    const s = finishScreen(null, null, "printer", null, [], "switch_back", "Z-Mod's own screen, with HelixScreen kept installed");
    expect(s.heading).toBe("Your printer is back on Z-Mod's own screen");
    expect(s.lines).toEqual(["HelixScreen is still installed."]);
  });
});

describe("a removal from a printer that had no screen on", () => {
  it("says the screen stays blank and how to turn one on", () => {
    const s = finishScreen(null, null, "printer", null, [], "remove", "Forge-X's headless mode, with no screen", true);
    expect(s.lines[0]).toMatch(/stays blank/);
    expect(s.lines[1]).toMatch(/SET_MOD PARAM=display/);
  });
});

describe("a switch back that stopped part-way", () => {
  it("never says the printer was switching to HelixScreen", () => {
    expect(stoppedState("moonraker_gcode", "switch_back")).toMatch(/its other screen/);
  });
});

describe("sentence", () => {
  it("leaves a file's name as it is written", () => {
    expect(sentence("install.sh step 4 failed")).toBe("install.sh step 4 failed.");
    expect(sentence("the printer said no")).toBe("The printer said no.");
  });
});

describe("a run the installer turned down", () => {
  it("is not called unsupported when the user can put it right", () => {
    expect(refusedHeading("install", "require", true)).toBe("The install didn't start");
  });
  it("is called unsupported only when an install or update checked the printer itself", () => {
    expect(refusedHeading("install", "require")).toMatch(/can't be set up/);
    expect(refusedHeading("update", "helix_install")).toBe("The update didn't start");
    expect(refusedHeading("restore_backup", "restore_backup")).toBe("The restore didn't start");
    expect(refusedHeading("remove", "require")).toBe("The removal didn't start");
  });
});

describe("the finish screen of an update", () => {
  it("names the version an update installed", () => {
    const s = finishScreen("note", "the BTT K-Touch restarted running HelixScreen v1.1.0-beta.10", "BTT K-Touch", "v1.1.0-beta.10");
    expect(s.heading).toBe("HelixScreen updated to v1.1.0-beta.10");
  });
  it("says installed only for a first install", () => {
    expect(finishScreen(null, null, "Creality K1", null).heading).toBe("HelixScreen is installed");
    expect(finishScreen(null, null, "Creality K1", "v1.0.5").heading).toBe("HelixScreen updated to v1.0.5");
  });
});

describe("a confirm", () => {
  it("that warns opens with a caution heading", () => {
    expect(confirmHeading(true)).toBe("Check this before you continue");
  });
  it("that is routine has no heading", () => {
    expect(confirmHeading(false)).toBeNull();
    expect(confirmHeading(undefined)).toBeNull();
  });
});

describe("the recovery screen", () => {
  it("names where set-aside print files are and how they come back", () => {
    const t = setAsideText({ count: 3, path: "/usr/data/printer_data/gcodes/.helix-kept" });
    expect(t).toMatch(/^Your 3 print files are safe on the printer in \/usr\/data\/printer_data\/gcodes\/\.helix-kept\./);
    expect(t).toMatch(/running the installer on this printer again/);
    expect(setAsideText({ count: 1, path: "/g" })).toMatch(/^Your 1 print file is safe/);
  });
  it("names the run that stopped, not always an install", () => {
    expect(stoppedState(null)).toMatch(/until the install is finished/);
    expect(stoppedState(null, "remove")).toMatch(/until the removal is finished/);
    expect(stoppedState("helix_install", "remove")).toMatch(/only partly removed/);
    expect(stepLabel("helix_install", true, "remove")).toBe("Removing HelixScreen");
    expect(stoppedState("helix_install", "install")).toMatch(/only partly installed/);
    expect(setAsideText({ count: 1, path: "/g" }, "remove")).toMatch(/Finishing the removal puts them back/);
  });
});

describe("the name of a run in a sentence", () => {
  it("has the right article and purpose", () => {
    expect([undefined, "install", "remove", "restore_backup", "backup"].map((t) => aRun(t as never))).toEqual([
      "an install",
      "an install",
      "a removal",
      "a restore",
      "a backup",
    ]);
    expect(runPurpose("remove")).toBe("remove HelixScreen");
    expect(runPurpose("install")).toBe("install HelixScreen");
  });
});

describe("a run that stopped before its point of no return", () => {
  const putBack = { step: 4, text: 'your 2 print files from an earlier run were put back in the folder "Kept"', warn: false };
  it("says nothing changed when nothing did", () => {
    expect(unchangedLines([])).toEqual(["Nothing on your printer was changed."]);
  });
  it("names print files a restore moved, and only then says nothing else changed", () => {
    expect(unchangedLines([putBack])).toEqual([
      'Your 2 print files from an earlier run were put back in the folder "Kept".',
      "Nothing else on your printer was changed.",
    ]);
  });
  it("does the same on an up-to-date finish", () => {
    const s = finishScreen("up_to_date", "1.1.0 is installed", "Creality K1", null, [putBack]);
    expect(s.lines).toContain("Nothing else on your printer was changed.");
    expect(s.lines.join(" ")).toMatch(/put back/);
  });
});

describe("a long wait", () => {
  it("shows the elapsed time as a clock", () => {
    expect(clockText(0)).toBe("0:00");
    expect(clockText(95.9)).toBe("1:35");
    expect(clockText(600)).toBe("10:00");
    expect(clockText(3725)).toBe("1:02:05");
    expect(clockText(-3)).toBe("0:00");
  });
  it("says how long it usually takes, in whole minutes", () => {
    expect(usuallyText(240)).toBe("Usually about 4 minutes.");
    expect(usuallyText(60)).toBe("Usually about 1 minute.");
    expect(usuallyText(150)).toBe("Usually about 3 minutes.");
    expect(usuallyText(20)).toBe("Usually about 1 minute.");
    expect(usuallyText(2400)).toBe("Usually about 40 minutes.");
  });
});

describe("a removal or a restore", () => {
  it("is not called an install", () => {
    expect(runNoun("remove")).toBe("removal");
    expect(stoppedHeading("restore_backup")).toBe("Restore stopped");
    expect(stoppedHeading(undefined)).toBe("Install stopped");
  });
  it("finishes by saying what it did, not that HelixScreen is installed", () => {
    const kept = [{ step: 2, text: "a backup is in /b", warn: false }];
    const s = finishScreen(null, null, "QIDI Q2", null, kept, "remove");
    expect(s.heading).toBe("HelixScreen is removed");
    expect(s.lines).toEqual(["Your QIDI Q2 may restart on its own.", "A backup is in /b."]);
    expect(finishScreen(null, null, "QIDI Q2", null, [], "restore_backup").heading).toBe("Your backup is restored");
  });
  it("never says the printer may restart once it is back from the run's own restart", () => {
    const kept = [{ step: 2, text: "a backup is in /b", warn: false }];
    const name = "FlashForge Adventurer 5M Pro";
    const back = finishScreen(null, null, name, null, kept, "remove", "the stock FlashForge screen", true);
    expect(back.lines[0]).toBe("Your FlashForge Adventurer 5M Pro has restarted and is back on the stock FlashForge screen.");
    expect(finishScreen(null, null, name, null, kept, "remove", null, true).lines[0]).toBe(
      "Your FlashForge Adventurer 5M Pro has restarted.",
    );
    expect(finishScreen(null, null, name, null, [], "install", null, true).lines[0]).toBe(
      "Your FlashForge Adventurer 5M Pro has restarted, and its screen shows HelixScreen.",
    );
  });
  it("says what a removal put back, and shows the backup folder on its own", () => {
    const kept = [{ step: 2, text: "A backup of the printer config is in this folder", warn: false, path: "/b/q2-1" }];
    const s = finishScreen(null, null, "QIDI Q2", null, kept, "remove", "QIDI's own screen");
    expect(s.lines).toEqual([
      "Your QIDI Q2 is back on QIDI's own screen. It may restart on its own.",
      "A backup of the printer config is in this folder.",
    ]);
    expect(s.folder).toEqual({ path: "/b/q2-1", here: true });
    expect(finishScreen(null, null, "QIDI Q2", null, kept, "restore_backup", "QIDI's own screen").lines[0]).toBe(
      "Your QIDI Q2 may restart on its own.",
    );
  });
});

describe("a restore from a backup kept on the printer", () => {
  const notes = [
    { step: 1, text: "The backup was written back: 151 files", warn: false },
    { step: 1, text: "The backup on your printer was deleted to free up its space", warn: false },
    {
      step: 1,
      text: "A copy of it is still on this computer, in this folder",
      warn: false,
      path: "/home/sam/.local/share/helixscreen-installer/backups/q2-20261215T112958Z",
    },
  ];
  it("says the printer copy is gone and shows where the computer copy is", () => {
    const s = finishScreen(null, null, "QIDI Q2", null, notes, "restore_backup");
    expect(s.heading).toBe("Your backup is restored");
    expect(s.lines).toEqual([
      "Your QIDI Q2 may restart on its own.",
      "The backup was written back: 151 files.",
      "The backup on your printer was deleted to free up its space.",
      "A copy of it is still on this computer, in this folder.",
    ]);
    expect(s.folder?.path).toBe("/home/sam/.local/share/helixscreen-installer/backups/q2-20261215T112958Z");
  });
  it("warns when the printer copy could not be deleted", () => {
    const kept = [
      notes[0],
      { step: 1, text: "The backup on your printer could not be deleted, so it still takes up space there", warn: true },
    ];
    const s = finishScreen(null, null, "QIDI Q2", null, kept, "restore_backup");
    expect(s.warnings).toEqual(["The backup on your printer could not be deleted, so it still takes up space there."]);
    expect(s.folder).toBeNull();
  });
});

describe("a backup run", () => {
  it("is called a backup", () => {
    expect(runNoun("backup")).toBe("backup");
    expect(stoppedHeading("backup")).toBe("Backup stopped");
  });
  it("finishes by saying where the backup is and that nothing changed", () => {
    const kept = [{ step: 1, text: "A backup of the printer config is in this folder", warn: false, path: "/b/k1-1" }];
    const s = finishScreen(null, null, "Creality K1", null, kept, "backup");
    expect(s.heading).toBe("Your printer is backed up");
    expect(s.lines).toEqual(["A backup of the printer config is in this folder.", "Nothing on your printer was changed."]);
    expect(s.folder?.path).toBe("/b/k1-1");
    expect(finishScreen(null, null, "Creality K1", null, [], "backup").heading).toBe("No backup was made");
  });
  it("says a backup written onto the printer is the only change there", () => {
    const kept = [
      {
        step: 1,
        text: "A backup of the printer config is in this folder on your printer",
        warn: false,
        path: "/g/.helix_backups/q2-1",
        on_printer: true,
      },
    ];
    const s = finishScreen(null, null, "QIDI Q2", null, kept, "backup");
    expect(s.lines).toEqual([
      "A backup of the printer config is in this folder on your printer.",
      "Nothing else on your printer was changed.",
    ]);
  });
});

describe("the answers to a question", () => {
  const choice = (label: string, image: string | null = null) => ({ value: label, label, image });
  it("are tiles while every label is short", () => {
    expect(answersAsList([choice("Keep the printer's newer files"), choice("Replace them with the backup")])).toBe(false);
  });
  it("are a list once a label is a long sentence", () => {
    const long = "2026-12-03 14:40 UTC, 50 MB on the printer: print history and settings and printer config";
    expect(answersAsList([choice("Yes"), choice(long)])).toBe(true);
  });
  it("stay tiles when they carry pictures", () => {
    const long = "The screen with the round button in the lower right corner of the printer";
    expect(answersAsList([choice(long, "a.png"), choice("Other", "b.png")])).toBe(false);
  });
});

describe("the warning under a running step", () => {
  const plain = "Installing HelixScreen";
  const warns = "The printer is restarting now. Do not power off the printer.";
  it("warns and says it takes a while when nothing else on the screen does", () => {
    expect(progressWarning("helix_install", plain, null)).toBe("Do not turn off your printer. Most printers take 1 to 5 minutes.");
    expect(progressWarning("helix_install", plain, null, "remove")).toMatch(/1 to 2 minutes/);
  });
  it("is not said twice when the step's own message warns", () => {
    expect(progressWarning("wait_for", warns, null)).toBe("This can take several minutes.");
  });
  it("leaves the time to the clock when the usual time is known", () => {
    expect(progressWarning("helix_install", plain, 240)).toBe("Do not turn off your printer.");
  });
  it("is absent when the message warns and the clock gives the time", () => {
    expect(progressWarning("wait_for", warns, 240)).toBeNull();
  });
  it("keeps the K-Touch wording", () => {
    expect(progressWarning("serial_flash", "Writing", null)).toBe("Do not unplug the K-Touch. This takes about 3 minutes.");
  });
});

describe("photoUrls", () => {
  const base = "https://releases.example.org/installer/img/";
  it("tries each picture built in first, then published", () => {
    expect(photoUrls(["printers/voron-v2.png", "printers/generic-corexy.png"], base)).toEqual([
      "printers/voron-v2.png",
      `${base}printers/voron-v2.png`,
      "printers/generic-corexy.png",
      `${base}printers/generic-corexy.png`,
    ]);
  });
  it("tries a picture once, and skips one that names nothing", () => {
    expect(photoUrls(["printers/a.png", null, "printers/a.png"], base)).toEqual(["printers/a.png", `${base}printers/a.png`]);
  });
  it("has only the built-in copy when the list came from no address", () => {
    expect(photoUrls(["printers/a.png"], null)).toEqual(["printers/a.png"]);
  });
});

describe("the busy screen", () => {
  const busy = (over: Partial<Busy> = {}): Busy => ({
    stages: [
      { kind: "connect", state: "done" },
      { kind: "update", state: "current" },
      { kind: "start", state: "to_come" },
    ],
    doing: null,
    activity: null,
    amount: null,
    since_unix: 0,
    usually_s: null,
    can_stop: false,
    stopping: false,
    ...over,
  });

  it("heads with what the engine says it is doing", () => {
    expect(busyHeading(busy({ doing: "Updating HelixScreen 1.0.3 → 1.1.4" }))).toBe("Updating HelixScreen 1.0.3 → 1.1.4");
  });

  it("heads with the current stage when the engine has not said", () => {
    expect(busyHeading(busy())).toBe(STAGE_HEADINGS.update);
  });

  it("does not repeat a warning the step's own message gives under the heading", () => {
    const restart = busy({
      doing: "Restarting your printer",
      why: "The printer is restarting now. Do not power off the printer.",
      usually_s: 60,
    });
    expect(progressWarning("wait_for", busyWords(restart), restart.usually_s)).toBeNull();
  });

  it("words bytes, files and the installer's steps", () => {
    expect(amountText({ done: 18_400_000, total: 31_200_000, unit: "bytes" })).toBe("18 MB of 31 MB");
    expect(amountText({ done: 37, total: 151, unit: "files" })).toBe("37 of 151 files");
    // A bar only: counted out, they would read as a second count beside the stages.
    expect(amountText({ done: 3, total: 6, unit: "steps" })).toBeNull();
  });

  it("names every stage the engine can send", () => {
    for (const label of [...Object.values(STAGE_LABELS), ...Object.values(STAGE_HEADINGS)]) {
      expect(label).not.toBe("");
    }
  });
});

describe("a search's progress line", () => {
  const view = (over: Partial<SearchView> = {}): SearchView => ({
    stage: "looking",
    addresses: 253,
    tried: 105,
    answered: 2,
    asked: 0,
    since_unix: 0,
    ...over,
  });

  it("counts the addresses tried and the ones that answered", () => {
    const line = searchLine(view());
    expect(line).toContain("105");
    expect(line).toContain("253");
    expect(line).toContain("2 answered");
  });

  it("says which addresses are being asked once the knocking is over", () => {
    expect(searchLine(view({ stage: "asking" }))).toContain("2 addresses");
    expect(searchLine(view({ stage: "asking", answered: 1 }))).toContain("one address");
  });

  it("says nothing answered rather than asking no one", () => {
    expect(searchLine(view({ stage: "asking", answered: 0 }))).not.toMatch(/asking/i);
  });
});
