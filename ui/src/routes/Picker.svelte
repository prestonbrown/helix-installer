<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- Choosing the printer: the ones found on the network, or a model and address typed by hand. -->
<script lang="ts">
  import { onMount, tick } from "svelte";
  import * as api from "../lib/api";
  import { ApiError } from "../lib/api";
  import {
    addressHelp,
    cardStepsLine,
    cardSubtitle,
    cardTitle,
    emptyLines,
    manualModels,
    manualNext,
    modelOffer,
    modelOfferLine,
    noAnswerLines,
    readyLine,
    removeLabel,
    removeLine,
    startLabel,
    unsupportedLines,
    whereLine,
    worksInstead,
  } from "../lib/candidates";
  import { deleteQuestion, keptDeleteNote, keptLine } from "../lib/backup";
  import Copyable from "../lib/Copyable.svelte";
  import SearchStatus from "../lib/SearchStatus.svelte";
  import PrinterTile from "../lib/PrinterTile.svelte";
  import { focusScreen, radioKeys } from "../lib/focus";
  import { openGuide } from "../lib/open";
  import { session } from "../lib/session.svelte";
  import { sentence } from "../lib/text";
  import type { CandidateView, KeptBackup, PrinterView, Task } from "../lib/types";

  let { onstart }: { onstart: (runId: string) => void } = $props();

  let mode = $state<"list" | "manual">("list");
  let searching = $state(true);
  let found = $state<CandidateView[]>([]);
  let error = $state<ApiError | null>(null);
  let busy = $state<string | null>(null);
  let recording = $state<{ name: string; json: string } | null>(null);

  let model = $state<string | null>(null);
  const manual = $derived(manualModels(session.printers));
  let address = $state("");
  let addressError = $state<string | null>(null);
  let addressField = $state<HTMLInputElement | null>(null);
  let root = $state<HTMLElement | null>(null);
  /** What Continue ran into, and the models the printer's own answer suggests instead. Both show
   * beside the Continue button, where the user is when it fails. */
  let continueError = $state<ApiError | null>(null);
  let continueOffer = $state<{ key: string; models: PrinterView[] } | null>(null);
  /** A network search that failed for a reason other than what was typed. */
  let networkFailure = $state<ApiError | null>(null);
  let network = $state("");
  let networkError = $state<string | null>(null);
  /** The network last searched when nothing on it answered. */
  let emptyNetwork = $state<string | null>(null);

  /** Backups kept on each card's printer, by card key. */
  let kept = $state<Record<string, KeptBackup[]>>({});
  /** The kept backup whose delete is being asked about. */
  let asking = $state<string | null>(null);
  let keptError = $state<{ key: string; text: string } | null>(null);

  /** Lists the backups kept on each printer that can restore one. A printer that cannot list
   * them shows none. */
  function loadKept(list: CandidateView[]) {
    for (const c of list.filter((c) => c.restore_backup)) {
      api
        .printerBackups(c.key)
        .then((l) => (kept = { ...kept, [c.key]: l }))
        .catch(() => {});
    }
  }

  async function deleteKept(key: string, path: string) {
    busy = key;
    keptError = null;
    try {
      kept = { ...kept, [key]: await api.deletePrinterBackup(key, path) };
      asking = null;
    } catch (e) {
      const err = e as ApiError;
      keptError = { key, text: err.kind === "not_deleted" ? `${err.message} ${sentence(err.detail)}` : err.message };
    } finally {
      busy = null;
    }
  }

  function rememberTyped(list: CandidateView[]) {
    const known = new Set(session.typedAddresses);
    for (const c of list) if (c.answered && c.connection === "network") known.add(c.address);
    session.typedAddresses = [...known];
  }

  /** The printers found before by a typed address or network that this search missed. */
  async function askTyped(here: CandidateView[]): Promise<CandidateView[]> {
    const missed = session.typedAddresses.filter((a) => !here.some((c) => c.address === a));
    const asked = await Promise.all(missed.map((a) => api.addManualHost(a).catch(() => null)));
    return asked.filter((c): c is CandidateView => c !== null && c.answered);
  }

  /** The address is wrong or missing: says so, and puts the user back in its field. */
  function wrongAddress(message: string) {
    addressError = message;
    tick().then(() => {
      addressField?.scrollIntoView({ block: "center" });
      addressField?.focus();
    });
  }

  function show(next: "list" | "manual") {
    mode = next;
    tick().then(() => focusScreen(root));
  }

  async function search() {
    searching = true;
    error = null;
    try {
      const here = await api.discover();
      found = [...here, ...(await askTyped(here))];
      loadKept(found);
    } catch (e) {
      error = e as ApiError;
    } finally {
      searching = false;
    }
  }

  async function start(key: string, printerId: string | null = null) {
    busy = key;
    error = null;
    try {
      onstart(await api.startRun(key, printerId));
    } catch (e) {
      error = e as ApiError;
    } finally {
      busy = null;
    }
  }

  async function startTask(key: string, task: Task) {
    busy = key;
    error = null;
    try {
      onstart(await api.startTask(key, task));
    } catch (e) {
      error = e as ApiError;
    } finally {
      busy = null;
    }
  }

  async function startManual() {
    error = null;
    addressError = null;
    continueError = null;
    continueOffer = null;
    const next = manualNext(model, address);
    if (next.kind === "need_address") {
      wrongAddress(next.message);
      return;
    }
    busy = "manual";
    let probed: CandidateView | null = null;
    try {
      const c = await api.addManualHost(address.trim());
      probed = c;
      rememberTyped([c]);
      if (next.kind === "start") {
        onstart(await api.startRun(c.key, next.model));
        return;
      }
      // First in the list, where the user lands.
      found = [c, ...found.filter((f) => f.key !== c.key)];
      loadKept([c]);
      rememberTyped([c]);
      show("list");
    } catch (e) {
      const err = e as ApiError;
      if (err.kind === "not_an_address") wrongAddress(err.message);
      else {
        continueError = err;
        const models = probed && model ? modelOffer(probed, model, session.printers) : [];
        if (probed && models.length > 0) continueOffer = { key: probed.key, models };
      }
    } finally {
      busy = null;
    }
  }

  /** Starts the printer at the typed address as `printerId`, the model its answer suggested. */
  async function useOffered(key: string, printerId: string) {
    model = printerId;
    continueError = null;
    continueOffer = null;
    busy = "manual";
    try {
      onstart(await api.startRun(key, printerId));
    } catch (e) {
      continueError = e as ApiError;
    } finally {
      busy = null;
    }
  }

  /** Switches to the model-and-address path with this card's address filled in. */
  function chooseByHand(c: CandidateView) {
    address = c.address;
    show("manual");
  }

  async function searchNetwork() {
    busy = "network";
    error = null;
    networkError = null;
    networkFailure = null;
    try {
      const typed = network.trim();
      const hits = await api.searchNetwork(typed);
      found = [...found.filter((f) => !hits.some((h) => h.key === f.key)), ...hits];
      loadKept(hits);
      rememberTyped(hits);
      emptyNetwork = hits.length === 0 ? typed : null;
      show("list");
    } catch (e) {
      const err = e as ApiError;
      if (err.kind === "not_an_address") {
        networkError = "That doesn't look like a network. Type it like 192.168.30.0/24 or 192.168.30.x.";
      } else if (err.kind === "network_refused") networkError = err.message;
      else networkFailure = err;
    } finally {
      busy = null;
    }
  }

  async function recordPrinter(c: CandidateView) {
    try {
      recording = { name: cardTitle(c), json: await api.recordPrinter(c.key) };
    } catch (e) {
      error = e as ApiError;
    }
  }

  function verifiedLine(p: PrinterView): string | null {
    if (!p.verified) return null;
    if (p.verified.by === "helixscreen") {
      return p.verified.firmware
        ? `Tested by HelixScreen on firmware ${p.verified.firmware}`
        : "Tested by HelixScreen";
    }
    return "Tested by other owners";
  }

  onMount(search);
</script>

{#snippet failure(e: ApiError)}
  <div class="notice danger" role="alert">
    <p>{api.pickFailure(e)}</p>
    {#if e.doc}
      <button class="link" onclick={() => openGuide(e.doc!)}>Open the install guide</button>
    {/if}
  </div>
{/snippet}

<div bind:this={root}>
{#if mode === "list"}
  <header class="head">
    <h1>Choose your printer</h1>
    <p class="muted">
      Make sure your printer is switched on and on the same network as this computer. A K-Touch screen
      can be plugged into this computer by USB instead.
    </p>
  </header>

  {#if error}{@render failure(error)}{/if}

  {#if emptyNetwork && !searching}
    <div class="notice info" role="status">
      <p>Nothing on {emptyNetwork} looks like a printer. Check that the printer is on that network and switched on.</p>
    </div>
  {/if}

  {#if searching}
    <div class="searching card">
      <div class="spinner" aria-hidden="true"></div>
      <div>
        <h2>Looking for printers on your network</h2>
        <SearchStatus network={false} />
      </div>
    </div>
  {:else if found.length === 0}
    <div class="card empty">
      <h2>No printers found</h2>
      <p class="muted">The installer looked on your network and on this computer's USB ports.</p>
      <ul class="tips muted">
        {#each emptyLines(session.platform) as line}<li>{line}</li>{/each}
      </ul>
    </div>
  {:else}
    <ul class="found">
      {#each found as c (c.key)}
        <li class="card candidate">
          <PrinterTile photos={c.photos} name={c.model ?? c.name} />
          <div class="about">
            <h2>{cardTitle(c)}</h2>
            {#if cardSubtitle(c)}<p class="kind">{cardSubtitle(c)}</p>{/if}
            {#if cardStepsLine(c)}<p class="muted small">{cardStepsLine(c)}</p>{/if}
            <p class="muted address">{whereLine(c)}</p>
            {#if c.status === "ready"}
              <p class="status ok">{readyLine(c)}</p>
              {#if c.remove}<p class="muted small">{removeLine(c.remove)}</p>{/if}
            {:else if c.status === "choose"}
              {#if c.helix_version !== null}
                <p class="status ok">{readyLine(c)}</p>
                {#if c.remove}<p class="muted small">{removeLine(c.remove)}</p>{/if}
              {/if}
              <p class="status">Which model is this?</p>
              <div class="choices">
                {#each c.choices as p (p.id)}
                  <button disabled={busy !== null} onclick={() => start(c.key, p.id)}>{p.name}</button>
                {/each}
              </div>
            {:else if c.status === "unsupported"}
              {@const [status, why] = unsupportedLines(c)}
              <p class="status warn">{status}</p>
              {#if why}<p class="muted small">{why}</p>{/if}
              {@const instead = worksInstead(c.doc)}
              {#if instead}<p class="small instead"><strong>What works instead:</strong> {instead}</p>{/if}
            {:else}
              <p class="status warn">{noAnswerLines.status}</p>
              <ul class="tips muted small">
                {#each noAnswerLines.checks as line}<li>{line}</li>{/each}
              </ul>
            {/if}
            {#if kept[c.key]?.length}
              <div class="kept">
                <p class="kept-head">Backups kept on this printer</p>
                <p class="muted small">They take up space there until you delete them.</p>
                <ul>
                  {#each kept[c.key] as k (k.path)}
                    <li>
                      {#if asking === k.path}
                        <div class="kept-ask">
                          <p>{deleteQuestion(k)}</p>
                          <code class="kept-folder">{k.path}</code>
                          <div class="kept-actions">
                            <button class="kept-delete" disabled={busy !== null} onclick={() => deleteKept(c.key, k.path)}>
                              Delete it
                            </button>
                            <button disabled={busy !== null} onclick={() => (asking = null)}>Keep it</button>
                          </div>
                        </div>
                      {:else}
                        <span>{keptLine(k)}</span>
                        {#if k.can_delete}
                          <button
                            class="link"
                            disabled={busy !== null}
                            onclick={() => {
                              asking = k.path;
                              keptError = null;
                            }}>Delete</button
                          >
                        {/if}
                      {/if}
                    </li>
                  {/each}
                </ul>
                {#if keptDeleteNote(kept[c.key])}<p class="muted small">{keptDeleteNote(kept[c.key])}</p>{/if}
                {#if keptError?.key === c.key}<p class="field-error" role="alert">{keptError.text}</p>{/if}
              </div>
            {/if}
            {#if session.recordMode}
              <button class="link" onclick={() => recordPrinter(c)}>Record this printer</button>
            {/if}
          </div>
          <div class="go">
            {#if c.status === "ready" || c.status === "choose"}
              {@const label = c.status === "ready" ? startLabel(c) : null}
              {#if label}
                <button class="primary" disabled={busy !== null} onclick={() => start(c.key)}>
                  {label}
                </button>
              {/if}
              {#if c.remove}
                <button data-task="remove" disabled={busy !== null} onclick={() => startTask(c.key, "remove")}>
                  {removeLabel(c.remove)}
                </button>
              {/if}
              {#if c.backup}
                <button class="link" disabled={busy !== null} onclick={() => startTask(c.key, "backup")}>
                  Back up this printer
                </button>
              {/if}
              {#if c.restore_backup}
                <button class="link" disabled={busy !== null} onclick={() => startTask(c.key, "restore_backup")}>
                  Restore from a backup
                </button>
              {/if}
            {:else if c.status === "unsupported" && c.doc}
              <button onclick={() => openGuide(c.doc!)}>Read the install guide</button>
            {:else if c.status === "no_answer"}
              <button onclick={() => chooseByHand(c)}>{noAnswerLines.action}</button>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  {/if}

  {#if recording}
    <section class="card recording">
      <h2>Recording of {recording.name}</h2>
      <p class="muted">Addresses and the serial number are hidden. Copy this into a new probe fixture.</p>
      <Copyable text={recording.json} rows={6} />
      <button class="link" onclick={() => (recording = null)}>Close</button>
    </section>
  {/if}

  <div class="actions">
    <button
      disabled={searching}
      onclick={() => {
        emptyNetwork = null;
        search();
      }}>Search again</button
    >
    <button class="link" onclick={() => show("manual")}>My printer isn't listed</button>
  </div>
{:else}
  <header class="head">
    <h1>Find your printer</h1>
    <p class="muted">Type your printer's address, or search the network it is on.</p>
  </header>

  <form
    id="by-address"
    onsubmit={(e) => {
      e.preventDefault();
      startManual();
    }}
  >
    <label class="field address-field">
      <span>Your printer's address</span>
      <input
        type="text"
        inputmode="decimal"
        placeholder="192.168.1.50"
        autocomplete="off"
        aria-invalid={addressError !== null}
        aria-describedby="address-help"
        bind:this={addressField}
        bind:value={address}
      />
    </label>
    {#if addressError}<p class="field-error" role="alert">{addressError}</p>{/if}
    <p id="address-help" class="muted small">{addressHelp(manual.models.find((p) => p.id === model))}</p>
  </form>

  <h2 class="second">Don't know the address? Search a network</h2>
  <p class="muted small">
    Type the network the printer is on, like 192.168.30.0/24 or 192.168.30.x. Only home and office networks of up
    to 254 addresses can be searched.
  </p>
  <form
    class="network-row"
    onsubmit={(e) => {
      e.preventDefault();
      if (network.trim() && busy === null) searchNetwork();
    }}
  >
    <label class="field address-field">
      <span class="visually-hidden">Network to search</span>
      <input type="text" placeholder="192.168.30.0/24" autocomplete="off" bind:value={network} />
    </label>
    <button type="submit" disabled={!network.trim() || busy !== null}>
      {busy === "network" ? `Searching ${network.trim()}\u2026` : "Search this network"}
    </button>
  </form>
  {#if busy === "network"}<SearchStatus network={true} />{/if}
  {#if networkError}<p class="field-error" role="alert">{networkError}</p>{/if}
  {#if networkFailure}{@render failure(networkFailure)}{/if}

  <h2 class="second">Printer model (optional)</h2>
  <p class="muted small">The installer asks the printer what it is. Pick the model only if that doesn't work.</p>
  <div class="models" role="radiogroup" aria-label="Printer model" use:radioKeys>
    {#each manual.models as p (p.id)}
      <button
        class="card model"
        class:selected={model === p.id}
        role="radio"
        aria-checked={model === p.id}
        onclick={() => (model = p.id)}
      >
        <PrinterTile photos={[p.photo]} name={p.name} size={72} />
        <span class="model-name">{p.name}</span>
        {#if verifiedLine(p)}<span class="muted small">{verifiedLine(p)}</span>{/if}
      </button>
    {/each}
  </div>
  {#each manual.usbLines as line}<p class="muted small usb-hint">{line}</p>{/each}

  <div class="actions sticky">
    {#if continueError}
      <div class="manual-feedback">
        {@render failure(continueError)}
        {#if continueOffer}
          {@const offer = continueOffer}
          <div class="manual-offer">
            <p>{modelOfferLine(offer.models)}</p>
            {#each offer.models as p (p.id)}
              <button disabled={busy !== null} onclick={() => useOffered(offer.key, p.id)}>Use {p.name}</button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
    <button
      class="primary"
      type="submit"
      form="by-address"
      disabled={busy !== null}
    >
      Continue
    </button>
    <button class="link" onclick={() => show("list")}>Back to the printers found</button>
  </div>
{/if}
</div>

<style>
  .head {
    margin-bottom: 1.5rem;
  }
  .searching,
  .empty {
    padding: 1.5rem;
    display: flex;
    gap: 1.25rem;
    align-items: center;
  }
  .empty {
    display: block;
  }
  .spinner {
    width: 36px;
    height: 36px;
    border-radius: 50%;
    border: 4px solid var(--surface-2);
    border-top-color: var(--accent);
    animation: spin 0.9s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .found {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 0.75rem;
  }
  .candidate {
    display: flex;
    gap: 1.25rem;
    align-items: center;
    padding: 1rem 1.25rem;
  }
  .about {
    flex: 1;
    min-width: 0;
  }
  .about h2 {
    margin: 0;
  }
  .kind {
    margin: 0.1rem 0 0;
    font-size: 0.95rem;
  }
  .address {
    margin: 0 0 0.25rem;
    font-size: 0.9rem;
  }
  .status {
    margin: 0;
    font-weight: 600;
  }
  .status.ok {
    color: var(--ok);
  }
  .status.warn {
    color: var(--warn);
  }
  .choices {
    display: flex;
    gap: 0.5rem;
    margin-top: 0.5rem;
    flex-wrap: wrap;
  }
  .choices button {
    padding: 0.4rem 0.9rem;
  }
  .go {
    flex: none;
    display: grid;
    gap: 0.5rem;
    justify-items: stretch;
  }
  .recording {
    margin-top: 1rem;
    padding: 1.25rem;
  }
  .models {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(170px, 1fr));
    gap: 0.75rem;
  }
  .model {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.5rem;
    padding: 1rem 0.75rem;
    text-align: center;
    font-weight: 400;
  }
  .model.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 2px var(--accent);
    background: var(--accent-soft);
  }
  .model-name {
    font-weight: 600;
  }
  .kept {
    margin-top: 0.75rem;
    padding-top: 0.5rem;
    border-top: 1px solid var(--border);
  }
  .kept-head {
    font-weight: 600;
    margin: 0;
  }
  .kept ul {
    list-style: none;
    margin: 0.25rem 0 0;
    padding: 0;
  }
  .kept li {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    flex-wrap: wrap;
  }
  .kept-ask {
    display: grid;
    gap: 0.5rem;
    padding: 0.5rem 0;
  }
  .kept-ask p {
    margin: 0;
  }
  .kept-folder {
    display: block;
    padding: 0.4rem 0.6rem;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    font-family: var(--mono);
    font-size: 0.8rem;
    overflow-wrap: anywhere;
    user-select: all;
  }
  .kept-actions {
    display: flex;
    gap: 0.5rem;
  }
  .kept-delete {
    color: var(--danger);
    border-color: var(--danger);
  }
  .small {
    font-size: 0.85rem;
  }
  .second {
    margin-top: 1.75rem;
  }
  .address-field {
    max-width: 320px;
    margin-bottom: 0.5rem;
  }
  .network-row {
    display: flex;
    gap: 0.75rem;
    align-items: center;
    flex-wrap: wrap;
  }
  .network-row .address-field {
    margin-bottom: 0;
  }
  .field-error {
    color: var(--danger);
    font-weight: 600;
  }
  .manual-feedback {
    flex-basis: 100%;
  }
  .manual-feedback .notice {
    margin: 0;
  }
  .manual-offer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.75rem;
    margin-top: 0.5rem;
  }
  .manual-offer p {
    margin: 0;
  }
  .tips {
    margin: 0.25rem 0 0;
    padding-left: 1.2rem;
  }
  .instead {
    margin: 0.25rem 0 0;
  }
  .usb-hint {
    margin-top: 0.75rem;
  }
  .visually-hidden {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
</style>
