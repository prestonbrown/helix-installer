// SPDX-License-Identifier: GPL-3.0-or-later
import { expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invoke = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));

import App from "../App.svelte";
import { installUpdate, update } from "./update.svelte";

it("shows in the window why an update failed, with the update still on offer", async () => {
  update.version = "0.3.0";
  expect(render(App).body).not.toContain('role="alert"');
  invoke.mockRejectedValueOnce({ kind: "update_refused", message: "engine detail", doc: null });
  await installUpdate();
  const body = render(App).body;
  expect(body).toContain('role="alert"');
  expect(body).toContain("engine detail");
  expect(body).toContain("0.3.0");
  expect(body).not.toMatch(/<button[^>]*disabled/);
  expect(body).toContain("Open the download page");

  // Waiting for printer work is over by itself: a download by hand would not help.
  invoke.mockRejectedValueOnce({ kind: "update_waits", message: "engine detail", doc: null });
  await installUpdate();
  const waiting = render(App).body;
  expect(waiting).toContain("engine detail");
  expect(waiting).toContain("0.3.0");
  expect(waiting).not.toContain("Open the download page");
});
