// SPDX-License-Identifier: GPL-3.0-or-later
// App-wide values every screen may read.
import type { PrinterView } from "./types";

export const session = $state({
  version: "",
  imageBase: null as string | null,
  /** `macos`, `windows` or `linux`. */
  platform: "",
  printers: [] as PrinterView[],
  /** Addresses of printers found by a typed address or network, which this computer's own search
   * may not reach: every search asks them again. */
  typedAddresses: [] as string[],
  /** Revealed by clicking the version label five times. */
  recordMode: false,
});

export function printerName(id: string): string {
  return session.printers.find((p) => p.id === id)?.name ?? id;
}
