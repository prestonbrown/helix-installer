<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- A running step: the run's stages, what is happening now, a bar only for a measured amount,
     and how long the stage has been running. Everything shown is the engine's; this only words
     the stage kinds. -->
<script lang="ts">
  import type { Busy } from "./types";
  import { STAGE_LABELS, amountText, busyHeading, clockText, usuallyText } from "./text";

  let { busy }: { busy: Busy } = $props();

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });
  const elapsed = $derived(busy.since_unix > 0 ? Math.max(0, now / 1000 - busy.since_unix) : null);
  const amount = $derived(busy.amount ? amountText(busy.amount) : null);
  const percent = $derived(
    busy.amount ? Math.round((busy.amount.done / Math.max(1, busy.amount.total)) * 100) : 0,
  );
</script>

<div class="busy-view">
  <ol class="busy-stages">
    {#each busy.stages as st}
      <li class="busy-stage {st.state}" aria-current={st.state === "current" ? "step" : undefined}>
        <span class="busy-mark" aria-hidden="true">
          {#if st.state === "done"}
            <svg viewBox="0 0 24 24"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>
          {:else if st.state === "current"}
            <span class="busy-pulse"></span>
          {/if}
        </span>
        <span>{STAGE_LABELS[st.kind]}</span>
        {#if st.state === "done"}<span class="busy-sr">(done)</span>{/if}
      </li>
    {/each}
  </ol>

  <div class="busy-now">
    <h1 aria-live="polite">{busyHeading(busy)}</h1>
    {#if busy.why}<p class="busy-why muted">{busy.why}</p>{/if}
    {#if busy.amount}
      <div
        class="busy-bar"
        role="progressbar"
        aria-label={amountText(busy.amount) ?? busyHeading(busy)}
        aria-valuemin="0"
        aria-valuemax="100"
        aria-valuenow={percent}
      >
        <span style:width={`${percent}%`}></span>
      </div>
    {/if}
    <p class="busy-figures" role="timer">
      {#if amount}<strong>{amount}</strong>{/if}
      {#if elapsed !== null}
        <span class:muted={amount !== null}>
          {#if amount}{clockText(elapsed)} so far{:else}<strong>{clockText(elapsed)}</strong> so far{/if}
        </span>
      {/if}
      {#if busy.usually_s}<span class="muted">{usuallyText(busy.usually_s)}</span>{/if}
    </p>
    {#if busy.activity}
      <p class="busy-activity" aria-live="polite">
        <span class="busy-live" aria-hidden="true"></span>{busy.activity}
      </p>
    {/if}
  </div>
</div>

<style>
  .busy-view {
    display: grid;
    grid-template-columns: minmax(180px, 230px) 1fr;
    gap: 2rem;
    align-items: start;
  }
  .busy-stages {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 0.85rem;
  }
  .busy-stage {
    display: flex;
    align-items: center;
    gap: 0.6rem;
    color: var(--text-muted);
  }
  .busy-stage.done {
    color: var(--text);
  }
  .busy-stage.current {
    color: var(--text);
    font-weight: 700;
  }
  .busy-mark {
    flex: none;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    border: 2px solid var(--border);
    display: grid;
    place-items: center;
  }
  .done .busy-mark {
    background: var(--accent);
    border-color: var(--accent);
  }
  .done .busy-mark svg {
    width: 14px;
    height: 14px;
    fill: none;
    stroke: var(--accent-text);
    stroke-width: 3;
  }
  .current .busy-mark {
    border-color: var(--accent);
  }
  .busy-pulse,
  .busy-live {
    border-radius: 50%;
    background: var(--accent);
    animation: busy-pulse 1.6s ease-in-out infinite;
  }
  .busy-pulse {
    width: 10px;
    height: 10px;
  }
  .busy-live {
    flex: none;
    width: 8px;
    height: 8px;
  }
  @keyframes busy-pulse {
    50% {
      opacity: 0.3;
    }
  }
  .busy-sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }
  .busy-now h1 {
    margin-top: 0;
  }
  .busy-why {
    margin: -0.25rem 0 0.75rem;
  }
  .busy-bar {
    height: 10px;
    border-radius: 5px;
    background: var(--surface-2);
    overflow: hidden;
    margin: 1rem 0 0.5rem;
  }
  .busy-bar span {
    display: block;
    height: 100%;
    background: var(--accent);
    transition: width 0.3s;
  }
  .busy-figures {
    display: flex;
    flex-wrap: wrap;
    gap: 0.75rem;
    align-items: baseline;
    margin: 0.5rem 0;
  }
  .busy-figures strong {
    font-variant-numeric: tabular-nums;
  }
  .busy-activity {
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
  @media (prefers-reduced-motion: reduce) {
    .busy-pulse,
    .busy-live {
      animation: none;
    }
  }
  @media (max-width: 640px) {
    .busy-view {
      grid-template-columns: 1fr;
    }
  }
</style>
