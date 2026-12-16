<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<script lang="ts">
  import type { Busy, BusyAmount, BusyStage } from "./types";
  import { clockText, formatBytes } from "./text";

  let { busy }: { busy: Busy } = $props();

  const STAGE_LABELS: Record<BusyStage["kind"], string> = {
    connect: "Connect to your printer",
    check: "Check your printer",
    back_up: "Back up your printer",
    download: "Download HelixScreen",
    send: "Send it to your printer",
    install: "Install HelixScreen",
    restart: "Start HelixScreen",
  };

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });
  const elapsed = $derived(Math.max(0, now / 1000 - busy.since_unix));

  function amountText(a: BusyAmount): string {
    if (a.unit === "bytes") return `${formatBytes(a.done)} of ${formatBytes(a.total)}`;
    if (a.unit === "files") return `${a.done} of ${a.total} files`;
    return `Step ${a.done} of ${a.total}`;
  }

  function usually(s: number): string {
    if (s < 90) return `usually about ${Math.max(10, Math.round(s / 10) * 10)} seconds`;
    const m = Math.round(s / 30) / 2;
    return `usually about ${m} minutes`;
  }
</script>

<div class="busy">
  <ol class="stages">
    {#each busy.stages as st}
      <li class={st.state} aria-current={st.state === "current" ? "step" : undefined}>
        <span class="mark" aria-hidden="true">
          {#if st.state === "done"}
            <svg viewBox="0 0 24 24"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>
          {:else if st.state === "current"}
            <span class="pulse"></span>
          {/if}
        </span>
        <span class="label">{STAGE_LABELS[st.kind]}</span>
      </li>
    {/each}
  </ol>

  <div class="now">
    <h1>{busy.doing}</h1>
    {#if busy.amount}
      <div
        class="bar"
        role="progressbar"
        aria-valuemin="0"
        aria-valuemax={busy.amount.total}
        aria-valuenow={busy.amount.done}
      >
        <span style:width={`${Math.round((busy.amount.done / Math.max(1, busy.amount.total)) * 100)}%`}></span>
      </div>
      <p class="figures">
        <strong>{amountText(busy.amount)}</strong>
        <span class="muted">{clockText(elapsed)} so far</span>
      </p>
    {:else}
      <p class="figures" role="timer">
        <strong>{clockText(elapsed)}</strong>
        <span class="muted">so far{#if busy.usually_s}, {usually(busy.usually_s)}{/if}</span>
      </p>
    {/if}
    {#if busy.activity}
      <p class="activity" aria-live="polite"><span class="live-dot" aria-hidden="true"></span>{busy.activity}</p>
    {/if}
  </div>
</div>

<style>
  .busy {
    display: grid;
    grid-template-columns: minmax(180px, 230px) 1fr;
    gap: 2rem;
    align-items: start;
  }
  .stages {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 0.85rem;
  }
  .stages li {
    display: flex;
    align-items: center;
    gap: 0.6rem;
    color: var(--text-muted);
  }
  .stages li.done {
    color: var(--text);
  }
  .stages li.current {
    color: var(--text);
    font-weight: 700;
  }
  .mark {
    flex: none;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    border: 2px solid var(--border);
    display: grid;
    place-items: center;
  }
  .done .mark {
    background: var(--accent);
    border-color: var(--accent);
  }
  .done .mark svg {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: var(--accent-text);
    stroke-width: 3;
  }
  .current .mark {
    border-color: var(--accent);
  }
  .pulse {
    width: 10px;
    height: 10px;
    border-radius: 50%;
    background: var(--accent);
    animation: busy-pulse 1.6s ease-in-out infinite;
  }
  @keyframes busy-pulse {
    50% {
      opacity: 0.3;
    }
  }
  .now h1 {
    margin-top: 0;
  }
  .bar {
    height: 10px;
    border-radius: 5px;
    background: var(--surface-2);
    overflow: hidden;
    margin: 1rem 0 0.5rem;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 0.3s;
  }
  .figures {
    display: flex;
    gap: 0.75rem;
    align-items: baseline;
    margin: 0.5rem 0;
  }
  .figures strong {
    font-variant-numeric: tabular-nums;
  }
  .activity {
    margin: 1rem 0 0;
    padding: 0.6rem 0.8rem;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    font-family: var(--mono);
    font-size: 0.9rem;
    display: flex;
    gap: 0.6rem;
    align-items: center;
  }
  .live-dot {
    flex: none;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--accent);
    animation: busy-pulse 1.6s ease-in-out infinite;
  }
  @media (prefers-reduced-motion: reduce) {
    .pulse,
    .live-dot {
      animation: none;
    }
  }
  @media (max-width: 640px) {
    .busy {
      grid-template-columns: 1fr;
    }
  }
</style>
