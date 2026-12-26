// SPDX-License-Identifier: GPL-3.0-or-later
// Keyboard focus: where it goes when a screen replaces another, and arrow keys in radio groups.
import type { Action } from "svelte/action";

/** Moves focus to what a new screen starts with: the first empty text field of its
 * first form, else its heading,
 * so a keyboard or screen reader user starts there and not at the top of the window. */
export function focusScreen(root: HTMLElement | null | undefined): void {
  if (!root) return;
  const form = root.querySelector("form");
  const fields = [...(form?.querySelectorAll<HTMLInputElement>("input[type=text], input[type=password]") ?? [])];
  const target: HTMLElement = fields.find((f) => !f.value) ?? fields[0] ?? root.querySelector<HTMLElement>("h1") ?? root;
  if (!(target instanceof HTMLInputElement)) target.tabIndex = -1;
  target.focus({ preventScroll: target === root });
}

const STEP: Record<string, number> = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 };

/** Arrow keys choose within a group of `role="radio"` buttons, and Tab enters it once. */
export const radioKeys: Action<HTMLElement> = (group) => {
  const radios = () => [...group.querySelectorAll<HTMLElement>("[role=radio]")];
  const oneTabStop = () => {
    const all = radios();
    const stop = all.find((r) => r.getAttribute("aria-checked") === "true") ?? all[0];
    for (const r of all) r.tabIndex = r === stop ? 0 : -1;
  };
  const onkeydown = (e: KeyboardEvent) => {
    const all = radios();
    const at = all.indexOf(document.activeElement as HTMLElement);
    if (!(e.key in STEP) || at < 0) return;
    e.preventDefault();
    const next = all[(at + STEP[e.key] + all.length) % all.length];
    next.focus();
    next.click();
  };
  const watch = new MutationObserver(oneTabStop);
  watch.observe(group, { subtree: true, childList: true, attributes: true, attributeFilter: ["aria-checked"] });
  group.addEventListener("keydown", onkeydown);
  oneTabStop();
  return {
    destroy() {
      watch.disconnect();
      group.removeEventListener("keydown", onkeydown);
    },
  };
};
