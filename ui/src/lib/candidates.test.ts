// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it } from "vitest";
import manifestText from "../../../manifest/manifest.json?raw";
import { addressHelp, cardSubtitle, cardTitle, emptyLines, manualModels, manualNext, modelOffer, modelOfferLine, noAnswerLines, printerWord, readyLine, removeLabel, removeLine, runHeading, stepsLine, cardStepsLine, startLabel, unsupportedLines, whereLine, worksInstead } from "./candidates";
import type { CandidateView, PrinterView, RunInfo } from "./types";

const candidate = (over: Partial<CandidateView>): CandidateView => ({
  key: "k",
  address: "192.168.1.50",
  connection: "network",
  name: "Printer",
  photo: null,
  photos: [],
  model: null,
  printer_id: "p",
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
  ...over,
});

const ktouch = candidate({ key: "/dev/ttyUSB0", address: "/dev/ttyUSB0", connection: "usb", name: "BTT K-Touch" });

describe("whereLine", () => {
  it("gives a network printer's address", () => {
    expect(whereLine(candidate({}))).toBe("At 192.168.1.50");
  });
  it("says a K-Touch is connected by USB, with its port", () => {
    expect(whereLine(ktouch)).toBe("Connected by USB (/dev/ttyUSB0)");
  });
});

describe("readyLine", () => {
  it("names the installed HelixScreen when the printer said", () => {
    expect(readyLine(candidate({ helix_version: "1.0.3" }))).toBe("HelixScreen 1.0.3 is installed");
    expect(readyLine(candidate({ helix_version: "" }))).toBe("HelixScreen is installed");
  });
  it("says whether a newer release is out, when the release lists were read", () => {
    const behind = readyLine(candidate({ helix_version: "1.0.3", helix_offer: { newest: "1.1.2", newer: true } }));
    expect(behind).toContain("1.0.3");
    expect(behind).toContain("1.1.2");
    const current = readyLine(candidate({ helix_version: "1.1.2", helix_offer: { newest: "1.1.2", newer: false } }));
    expect(current).toContain("1.1.2");
    expect(current).toMatch(/up to date/);
    expect(current).not.toBe(behind);
  });
  it("is ready to install a network printer without HelixScreen", () => {
    expect(readyLine(candidate({}))).toBe("Ready to install");
  });
  it("does not claim to know what a USB screen runs before its install reads it", () => {
    expect(readyLine(ktouch)).toMatch(/checks what it runs/);
    expect(readyLine(ktouch)).not.toMatch(/Ready to install/);
  });
});

describe("startLabel", () => {
  it("installs or updates a network printer by what it reported", () => {
    expect(startLabel(candidate({}))).toBe("Install HelixScreen");
    expect(startLabel(candidate({ helix_version: "1.0.3" }))).toBe("Update HelixScreen");
  });
  it("offers an update only when a newer release is out, or when that could not be checked", () => {
    expect(startLabel(candidate({ helix_version: "1.1.2", helix_offer: { newest: "1.1.2", newer: false } }))).toBeNull();
    expect(startLabel(candidate({ helix_version: "1.0.3", helix_offer: { newest: "1.1.2", newer: true } }))).toBe("Update HelixScreen");
    expect(startLabel(candidate({ helix_version: "1.0.3", helix_offer: null }))).toBe("Update HelixScreen");
  });
  it("offers both for a USB screen, whose version is read once the install starts", () => {
    expect(startLabel(ktouch)).toBe("Install or update HelixScreen");
  });
});

const klipperHost = (host: string | null) =>
  candidate({ name: "Klipper host (Voron, MainsailOS, FluiddPi, KIAUH)", host_name: host, helix_version: "v1.1.0" });

const model = (id: string, name: string) => ({ id, name, photo: null, verified: null, usb_only: false, address_hint: null });

describe("the card's title and subtitle", () => {
  it("leads with the model the printer database names, over the printer's own name", () => {
    const c = { ...klipperHost("bigtreetech-cb1"), model: "Voron 2.4" };
    expect(cardTitle(c)).toBe("Voron 2.4");
    expect(cardSubtitle(c)).toBe("bigtreetech-cb1");
  });
  it("leads with what the installer takes it for when no model is known", () => {
    expect(cardTitle(candidate({ name: "Creality K1", host_name: "k1-office" }))).toBe("Creality K1");
    expect(cardTitle(klipperHost("mainsailos"))).toBe("Klipper printer");
    expect(cardSubtitle(klipperHost("mainsailos"))).toBe("mainsailos");
  });
  it("tells apart printers that run the same recipe", () => {
    const names = ["bigtreetech-cb1", "helixpi", "voronv0", "mainsailos"].map((h) => cardSubtitle(klipperHost(h)));
    expect(new Set(names).size).toBe(4);
  });
  it("drops a MAC-like suffix the host name plainly carries", () => {
    expect(cardSubtitle(klipperHost("voron-b827eb1a2b3c"))).toBe("voron");
    expect(cardSubtitle(klipperHost("k1-dc:a6:32:01:02:03"))).toBe("k1");
    expect(cardSubtitle(klipperHost("mainsailos-1a2b3c"))).toBe("mainsailos");
  });
  it("keeps any other suffix as the printer has it", () => {
    expect(cardSubtitle(klipperHost("voron-2024"))).toBe("voron-2024");
    expect(cardSubtitle(klipperHost("printer-facade"))).toBe("printer-facade");
    expect(cardSubtitle(klipperHost("bigtreetech-cb1"))).toBe("bigtreetech-cb1");
  });
  it("has no second line when the printer gives no host name", () => {
    expect(cardSubtitle(klipperHost(null))).toBeNull();
    expect(cardSubtitle(klipperHost("  "))).toBeNull();
  });
  it("names an ambiguous printer by the models it could be", () => {
    const c = candidate({
      status: "choose",
      name: "FlashForge Adventurer 5M or 5M Pro",
      host_name: "ad5m",
      printer_id: null,
      choices: [model("ad5m", "FlashForge Adventurer 5M"), model("ad5m_pro", "FlashForge Adventurer 5M Pro")],
    });
    expect(cardTitle(c)).toBe("FlashForge Adventurer 5M or 5M Pro");
  });
});

describe("a printer the installer turns away", () => {
  it("says so without promising it later, and gives the reason", () => {
    const c = candidate({
      status: "unsupported",
      reason: "this installer cannot put HelixScreen on a FlashForge Adventurer 5X with Forge-X",
    });
    expect(unsupportedLines(c)).toEqual([
      "The installer can't set up this printer. Its guide shows how to install by hand.",
      "This installer cannot put HelixScreen on a FlashForge Adventurer 5X with Forge-X.",
    ]);
  });
  it("leaves the reason out when there is none", () => {
    expect(unsupportedLines(candidate({ status: "unsupported" }))).toEqual([
      "The installer can't set up this printer. Its guide shows how to install by hand.",
    ]);
  });
});

describe("the models to type an address for", () => {
  const p = (id: string, name: string, usb_only = false): PrinterView => ({ id, name, photo: null, verified: null, usb_only, address_hint: null });
  it("keeps every printer reached by network, refused ones too, and points USB ones at the cable", () => {
    const m = manualModels([p("k1", "Creality K1"), p("forgex", "AD5X with Forge-X"), p("ktouch", "BTT K-Touch", true)]);
    expect(m.models.map((x) => x.id)).toEqual(["k1", "forgex"]);
    expect(m.usbLines).toEqual(["BTT K-Touch? Plug it in by USB instead."]);
  });
});

describe("the empty result", () => {
  const say = (os: string) => emptyLines(os).join(" ");
  it("tells only a Windows user about the CH340 driver", () => {
    expect(say("windows")).toMatch(/CH340/);
    expect(say("macos")).not.toMatch(/CH340/);
    expect(say("linux")).not.toMatch(/CH340/);
  });
  it("tells only a Mac user where to allow Local Network access", () => {
    expect(say("macos")).toContain("System Settings > Privacy & Security > Local Network");
    expect(say("windows")).not.toMatch(/Local Network/);
    expect(say("linux")).not.toMatch(/Local Network/);
  });
  it("always says to check the printer is on and on the same network", () => {
    for (const os of ["windows", "macos", "linux", ""]) expect(say(os)).toMatch(/switched on and on the same network/);
  });
});

describe("a printer that did not answer", () => {
  it("says what to check and points at choosing the model and address", () => {
    const text = noAnswerLines.checks.join(" ");
    expect(text).toMatch(/switched on and on the same network/);
    expect(text).toMatch(/stock software/);
    expect(text).toMatch(/model and address/);
    expect(noAnswerLines.action).toMatch(/model and address/i);
  });
});

describe("what works instead for a refused printer", () => {
  const guide = (anchor: string) => `https://helixscreen.org/guide/easy-installer-unsupported/#${anchor}`;
  it("is named for the guide section the printer's link points at", () => {
    expect(worksInstead(guide("snapmaker-u1"))).toMatch(/root access/);
    expect(worksInstead(guide("elegoo-neptune-4"))).toMatch(/remote screen/);
    expect(worksInstead(guide("flashforge-creator-5"))).toMatch(/Z-Mod/);
  });
  it("is absent for a link to any other guide", () => {
    expect(worksInstead(null)).toBeNull();
    expect(worksInstead("https://helixscreen.org/guide/install-ad5x/")).toBeNull();
    expect(worksInstead(guide("not-a-section"))).toBeNull();
  });
  it("covers every refused printer the printer list sends to the unsupported-printers guide", () => {
    const list = JSON.parse(manifestText);
    const docs: string[] = list.printers
      .map((p: { fallback: { doc?: string } }) => p.fallback.doc ?? "")
      .filter((d: string) => d.includes("/easy-installer-unsupported/"));
    expect(docs.length).toBeGreaterThan(0);
    for (const d of docs) expect(worksInstead(d), d).not.toBeNull();
  });
});

describe("manualNext", () => {
  it("starts with the picked model", () => {
    expect(manualNext("k1", " 192.168.1.50 ")).toEqual({ kind: "start", model: "k1" });
  });
  it("asks the address what it is when no model is picked", () => {
    expect(manualNext(null, "192.168.1.50")).toEqual({ kind: "probe" });
  });
  it("says the address is missing instead of doing nothing", () => {
    for (const model of ["k1", null]) {
      const next = manualNext(model, "  ");
      expect(next.kind).toBe("need_address");
      expect(next.kind === "need_address" && next.message).toMatch(/address/);
    }
  });
});

describe("modelOffer", () => {
  const model = (id: string, name: string): PrinterView => ({ id, name, photo: null, verified: null, usb_only: false, address_hint: null });
  const k1c = model("k1c", "Creality K1C");
  const ad5m = model("ad5m", "FlashForge Adventurer 5M");
  const k2 = model("k2", "Creality K2");
  const printers = [k1c, ad5m, k2];
  it("offers the model the printer answered as", () => {
    expect(modelOffer(candidate({ status: "ready", printer_id: "k1c" }), "ad5m", printers)).toEqual([k1c]);
  });
  it("offers the other models a printer that could be several might be", () => {
    expect(modelOffer(candidate({ status: "choose", printer_id: null, choices: [k1c, ad5m, k2] }), "ad5m", printers)).toEqual([k1c, k2]);
  });
  it("offers nothing when the answer names nothing else", () => {
    expect(modelOffer(candidate({ status: "ready", printer_id: "ad5m" }), "ad5m", printers)).toEqual([]);
    expect(modelOffer(candidate({ status: "no_answer", printer_id: null }), "ad5m", printers)).toEqual([]);
    expect(modelOffer(candidate({ status: "unsupported", printer_id: "k1c" }), "ad5m", printers)).toEqual([]);
  });
  it("names every model it offers", () => {
    const line = modelOfferLine([k1c, k2]);
    expect(line).toContain("Creality K1C");
    expect(line).toContain("Creality K2");
  });
});

describe("the manual address help", () => {
  const model = (hint: string | null): PrinterView => ({ id: "m", name: "M", photo: null, verified: null, usb_only: false, address_hint: hint });
  it("gives the picked model's own hint from the printer list", () => {
    expect(addressHelp(model("On the printer's screen, open Settings, then About."))).toMatch(/^On the printer's screen, open Settings, then About\./);
  });
  it("falls back to where printers usually show it when no model is picked or the model has no hint", () => {
    expect(addressHelp(undefined)).toMatch(/usually under Settings/);
    expect(addressHelp(model(null))).toMatch(/usually under Settings/);
  });
  it("always says what an address looks like", () => {
    expect(addressHelp(model("Look at the label."))).toMatch(/four numbers with dots/);
  });
});

describe("the removal line on a card", () => {
  it("says what the printer goes back to when the printer list says", () => {
    const remove = { restores_to: "QIDI's own screen" as string | null, keeps_installed: false };
    expect(removeLine(remove)).toBe("Removing it backs up the printer, then puts back QIDI's own screen.");
    expect(removeLine({ ...remove, restores_to: null })).toBe("Removing it backs up the printer first.");
    expect(removeLabel(remove)).toBe("Remove HelixScreen");
  });
  it("never says HelixScreen is removed when it only switches screens", () => {
    const remove = { restores_to: "Z-Mod's own screen, with HelixScreen kept installed", keeps_installed: true };
    expect(removeLabel(remove)).toBe("Switch back to Z-Mod's own screen");
    expect(removeLine(remove)).toMatch(/leaves HelixScreen installed/);
  });
});

describe("runHeading", () => {
  const run = (over: Partial<RunInfo>) =>
    ({ printer_name: "Klipper host", host_name: null, model: null, photos: [], ...over }) as RunInfo;

  it("names the run by the model its card showed, over the printer's own name", () => {
    expect(runHeading(run({ model: "Voron 2.4", host_name: "bigtreetech-cb1" }))).toEqual({
      title: "Voron 2.4",
      subtitle: "bigtreetech-cb1",
    });
    expect(runHeading(run({ model: "Voron 2.4" }))).toEqual({ title: "Voron 2.4", subtitle: null });
  });

  it("names it by the printer the run is for when the card named no model", () => {
    expect(runHeading(run({ host_name: "mainsailos" }))).toEqual({ title: "Klipper printer", subtitle: "mainsailos" });
  });
});

describe("stepsLine", () => {
  it("names the printer whose steps run when the detected model is not one of those", () => {
    expect(stepsLine("Creality K1 SE", "Creality K1 / K1C / K1 Max")).toBe("Uses the steps for Creality K1 / K1C / K1 Max");
  });
  it("says nothing without a model or when the steps are for that model", () => {
    expect(stepsLine(null, "Creality K1 Max")).toBeNull();
    expect(stepsLine("Creality K1 Max", "creality k1 max")).toBeNull();
    expect(stepsLine("Creality K1C", "Creality K1 / K1C / K1 Max")).toBeNull();
    expect(stepsLine("Qidi Q2", "QIDI Q2 / Max 4 / Plus 5")).toBeNull();
    expect(stepsLine("FlashForge Adventurer 5X", "FlashForge Adventurer 5X with Forge-X")).toBeNull();
    expect(stepsLine("Voron 2.4", "Klipper host (Voron, MainsailOS, FluiddPi, KIAUH)")).toBeNull();
  });
  it("is on a card only when the card can start those steps", () => {
    const c = { model: "Creality K1 SE", name: "Creality K1 Max" };
    expect(cardStepsLine(candidate({ ...c, status: "ready" }))).toBe("Uses the steps for Creality K1 Max");
    expect(cardStepsLine(candidate({ ...c, status: "unsupported" }))).toBeNull();
  });
});

describe("the printer in a sentence", () => {
  it("is its model, or just a printer when all that is known names several", () => {
    expect(printerWord({ model: "Voron 2.4", printer_name: "Klipper host (Voron)" })).toBe("Voron 2.4");
    expect(printerWord({ model: null, printer_name: "Klipper host (Voron)" })).toBe("printer");
    expect(printerWord({ model: null, printer_name: "FlashForge Adventurer 5M or 5M Pro" })).toBe("printer");
    expect(printerWord({ model: null, printer_name: "QIDI Q2 / Max 4 / Plus 5" })).toBe("printer");
    expect(printerWord({ model: null, printer_name: "BTT K-Touch" })).toBe("BTT K-Touch");
  });
});
