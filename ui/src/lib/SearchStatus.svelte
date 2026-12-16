<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- How far a running search for printers has got, read from the engine while it runs: the
     addresses tried and answered, then the printers being asked, with the time so far. -->
<script lang="ts">
  import * as api from "./api";
  import { clockText, searchLine } from "./text";
  import type { SearchView } from "./types";

  /** The search of a typed network, or of this computer's own networks. */
  let { network }: { network: boolean } = $props();

  const POLL_MS = 400;
  let view = $state<SearchView | null>(null);
  let now = $state(Date.now());

  $effect(() => {
    let live = true;
    const read = async () => {
      const v = await api.searchProgress(network).catch(() => null);
      if (live) view = v;
      now = Date.now();
    };
    read();
    const timer = setInterval(read, POLL_MS);
    return () => {
      live = false;
      clearInterval(timer);
    };
  });
</script>

<p class="search-status muted" role="status">
  {#if view}
    {searchLine(view)}<span class="search-clock">{clockText(now / 1000 - view.since_unix)}</span>
  {:else}
    Starting the search
  {/if}
</p>

<style>
  .search-status {
    margin: 0.25rem 0 0;
    font-variant-numeric: tabular-nums;
  }
  .search-clock {
    margin-left: 0.75rem;
  }
</style>
