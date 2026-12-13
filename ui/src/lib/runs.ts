// SPDX-License-Identifier: GPL-3.0-or-later
import type { RunInfo, RunSummary } from "./types";

/** Unfinished runs in the order the resume banner offers them: runs that already changed a
 * printer first, since that printer may not work until the install finishes; newest first
 * within each group (run ids sort by start time). */
export function resumeOrder(runs: RunSummary[]): RunSummary[] {
  return [...runs].sort(
    (a, b) => Number(b.committed) - Number(a.committed) || b.run_id.localeCompare(a.run_id),
  );
}

/** The run may be stopped from its screen, or put aside from the resume banner: it has not
 * changed the printer, and no backup or restore has Moonraker stopped. */
export function canStop(run: Pick<RunInfo | RunSummary, "committed" | "moonraker_stopped">): boolean {
  return !run.committed && !run.moonraker_stopped;
}
