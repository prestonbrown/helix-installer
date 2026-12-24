// SPDX-License-Identifier: GPL-3.0-or-later
// The installer's own update, offered wherever the window shows it.
import * as api from "./api";
import type { ApiError } from "./api";

export const update = $state({
  /** The newer version on offer, or null. */
  version: null as string | null,
  running: false,
  /** Why the last try to install it failed. */
  error: null as ApiError | null,
});

/** Installs the update; the app restarts into it unless this fails. */
export async function installUpdate(): Promise<void> {
  update.running = true;
  update.error = null;
  try {
    await api.installUpdate();
  } catch (e) {
    update.error = e as ApiError;
    update.running = false;
  }
}
