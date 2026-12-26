<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
<!-- One install, one screen per thing the installer needs from the user. -->
<script lang="ts">
  import { onMount, tick } from "svelte";
  import * as api from "../lib/api";
  import { ApiError } from "../lib/api";
  import BusyView from "../lib/BusyView.svelte";
  import Copyable from "../lib/Copyable.svelte";
  import Picture from "../lib/Picture.svelte";
  import PrinterTile from "../lib/PrinterTile.svelte";
  import { focusScreen, radioKeys } from "../lib/focus";
  import { openFolder, openGuide } from "../lib/open";
  import { printerName, session } from "../lib/session.svelte";
  import { signInInput, sudoInput } from "../lib/login";
  import {
    answersAsList,
    busyWords,
    confirmHeading,
    finishScreen,
    formatBytes,
    isUrl,
    noteFolder,
    paragraphs,
    progressWarning,
    refusedHeading,
    runNoun,
    runPurpose,
    sentence,
    stepLabel,
    stoppedHeading,
    unchangedLines,
    unsupported,
  } from "../lib/text";
  import { backupTitle, canSend, fits, leftOutLine, notCopied, partLine, partName, refusalLine, roomLine, shortLine, startChoice } from "../lib/backup";
  import { printerWord, runHeading, stepsLine } from "../lib/candidates";
  import { canStop } from "../lib/runs";
  import type { AdvanceView, BackupPrompt, BackupScope, BackupTarget, Busy, Input } from "../lib/types";
  import Recovery from "./Recovery.svelte";

  let {
    runId,
    onexit,
    onrestart,
  }: {
    runId: string;
    onexit: () => void;
    /** A refused run was started again as this new run. */
    onrestart: (runId: string) => void;
  } = $props();

  let view = $state<AdvanceView | null>(null);
  let busy = $state(false);
  let error = $state<ApiError | null>(null);
  let alive = true;

  let user = $state("");
  let password = $state("");
  let showPassword = $state(false);
  let useKey = $state(false);
  let passphrase = $state("");
  let sudoPassword = $state("");
  let loginRefused = $state(false);
  let drive = $state<string | null>(null);

  let target = $state<BackupTarget>("computer");
  let scope = $state<BackupScope>("all");
  let folder = $state("");
  let skipBackup = $state(false);
  let otherFolder = $state(false);
  let shownBackup: BackupPrompt | null = null;
  let startedByHand = $state(false);
  let signingIn = $state(false);
  let stopAsked = $state(false);
  let folderFailed = $state(false);
  let root = $state<HTMLElement | null>(null);

  const ev = $derived(view?.event ?? null);
  const run = $derived(view?.run ?? null);

  // The engine's busy view read while a long step (a download, an upload) still runs inside
  // `advance`; it gives way to the next event's own view.
  const BUSY_POLL_MS = 500;
  let liveBusy = $state<Busy | null>(null);
  let pollRound = 0;
  const shownBusy = $derived(ev?.event === "progress" ? (liveBusy ?? ev.busy ?? null) : null);

  const cannot = $derived(unsupported(run?.task, run?.step_kind ?? null, run?.fixable));
  /** What tells one screen from the next. Progress is one screen however often it is told. */
  const screenKey = $derived(
    ev === null ? "" : ev.event === "need_input" ? JSON.stringify([ev.event, ev.prompt, run?.step]) : ev.event,
  );
  $effect(() => {
    if (screenKey) tick().then(() => focusScreen(root?.querySelector<HTMLElement>("section.card")));
  });

  /** Stops the run while it works: the running `advance` returns it stopped. */
  function stopWorking() {
    stopAsked = true;
    api.stopRun(runId).catch(() => (stopAsked = false));
  }

  /** Starts what was refused again, from asking the printer what it is. */
  async function startAgain() {
    busy = true;
    error = null;
    try {
      onrestart(await api.startAgain(runId));
    } catch (e) {
      error = e as ApiError;
      busy = false;
    }
  }

  /** `api.advance`, reading the busy view every half second until it answers. */
  async function advanceWatched(input: Input | null = null): Promise<AdvanceView> {
    const round = ++pollRound;
    const timer = setInterval(async () => {
      const busy = await api.runBusy(runId).catch(() => null);
      if (round === pollRound && busy) liveBusy = busy;
    }, BUSY_POLL_MS);
    try {
      return await api.advance(runId, input);
    } finally {
      clearInterval(timer);
      if (round === pollRound) {
        pollRound++;
        liveBusy = null;
      }
    }
  }

  /** Sends the answer, then keeps asking while the engine reports progress. */
  async function send(input: Input | null = null) {
    busy = true;
    error = null;
    const sentLogin = input?.input === "login";
    signingIn = sentLogin;
    try {
      let v = await advanceWatched(input);
      while (alive) {
        view = v;
        if (v.event.event !== "progress") break;
        v = await advanceWatched();
      }
      loginRefused = sentLogin && v.event.event === "need_input" && v.event.prompt === "login";
      if (v.event.event === "need_input" && v.event.prompt === "backup" && !shownBackup) {
        shownBackup = v.event;
        ({ target, scope } = startChoice(v.event));
      }
      if (v.event.event === "need_input" && v.event.prompt === "login" && !user) {
        user = v.event.user_hint ?? "";
      }
    } catch (e) {
      error = e as ApiError;
    } finally {
      busy = false;
      signingIn = false;
      stopAsked = false;
    }
  }

  function signIn(e: SubmitEvent) {
    e.preventDefault();
    const input = signInInput({ user, password, useKey, passphrase });
    password = "";
    passphrase = "";
    send(input);
  }

  function giveSudoPassword(e: SubmitEvent) {
    e.preventDefault();
    const input = sudoInput(sudoPassword);
    sudoPassword = "";
    send(input);
  }

  function sendBackup(e: SubmitEvent) {
    e.preventDefault();
    const other = target === "computer" && otherFolder && folder.trim() ? folder.trim() : null;
    send({ input: "backup", value: { target, folder: other, scope, skip: skipBackup } });
  }

  /** The user started Moonraker on the printer: the run stops holding it, and closes when it
   * changed nothing. */
  async function forgetMoonraker() {
    busy = true;
    error = null;
    try {
      await api.forgetMoonraker(runId);
      onexit();
    } catch (e) {
      error = e as ApiError;
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    send();
    return () => (alive = false);
  });
</script>

{#snippet folderBox(kept: { path: string; here: boolean } | null)}
  {#if kept}
    <code class="folder">{@render path(kept.path)}</code>
    {#if kept.here}
      <div class="open-folder">
        <button onclick={() => openFolder(kept.path).catch(() => (folderFailed = true))}>Open folder</button>
        {#if folderFailed}<span class="muted small" role="status">The folder couldn't be opened. Copy its path instead.</span>{/if}
      </div>
    {/if}
  {/if}
{/snippet}

{#snippet stopLink()}
  {#if run && canStop(run)}
    <button class="link" disabled={busy} onclick={() => send({ input: "cancel" })}>Stop the {runNoun(run.task)}</button>
  {/if}
{/snippet}

<!-- After the installer failed to start Moonraker: the user may start it by hand. -->
{#snippet byHand()}
  {#if run?.moonraker_start_by_hand}
    {#if !startedByHand}
      <button class="link" disabled={busy} onclick={() => (startedByHand = true)}>I started Moonraker myself</button>
    {:else}
      <section class="card body" role="group" aria-label="Start Moonraker by hand">
        <p class="lead">Run this on the printer, then check that Fluidd or Mainsail opens.</p>
        <Copyable text={run.moonraker_start_by_hand} rows={2} />
        <ul>
          <li>The installer then stops trying to start Moonraker.</li>
          {#if run.committed}
            <li>The {runNoun(run.task)} stays listed until you finish it.</li>
          {:else}
            <li>This {runNoun(run.task)} is closed.</li>
          {/if}
        </ul>
        <div class="actions">
          <button class="primary" disabled={busy} onclick={forgetMoonraker}>Moonraker is running</button>
          <button class="link" disabled={busy} onclick={() => (startedByHand = false)}>Cancel</button>
        </div>
      </section>
    {/if}
  {/if}
{/snippet}

<!-- A folder path wraps after a slash, never inside a folder name. -->
{#snippet path(location: string)}
  {#each location.split(/(?<=\/)/) as part}{part}<wbr />{/each}
{/snippet}

<div class="run" bind:this={root}>
  {#if run}
    {@const named = runHeading(run)}
    <header class="strip">
      <PrinterTile photos={run.photos} name={named.subtitle ?? named.title} size={64} />
      <div class="who">
        <div class="printer">{named.title}</div>
        {#if named.subtitle}<div class="muted">{named.subtitle}</div>{/if}
        {#if stepsLine(run.model, run.printer_name)}<div class="muted steps-for">{stepsLine(run.model, run.printer_name)}</div>{/if}
        {#if run.total_steps > 0 && ev?.event !== "done" && !shownBusy}
          <div class="muted">
            Step {Math.min(run.step + 1, run.total_steps)} of {run.total_steps}: {stepLabel(run.step_kind, run.committed, run.task)}
          </div>
        {/if}
      </div>
      {#if run.total_steps > 0 && !shownBusy}
        <div
          class="steps"
          role="progressbar"
          aria-valuemin="0"
          aria-valuemax={run.total_steps}
          aria-valuenow={ev?.event === "done" ? run.total_steps : run.step}
        >
          {#each { length: run.total_steps } as _, i}
            <span class:done={ev?.event === "done" || i < run.step} class:now={i === run.step}></span>
          {/each}
        </div>
      {/if}
    </header>
  {/if}

  {#if error}
    <div class="notice danger" role="alert">
      <p>{error.message}</p>
      <div class="actions">
        <button class="primary" onclick={() => send()}>Try again</button>
        <button class="link" onclick={onexit}>Back to printers</button>
      </div>
    </div>
  {/if}

  {#if !ev}
    {#if !error}
      <div class="card body"><p class="muted">Getting ready…</p></div>
    {/if}
  {:else if ev.event === "need_input" && ev.prompt === "info"}
    <section class="card body">
      <Picture src={ev.image} class="shot" />
      {#each paragraphs(ev.text) as p}<p class="lead">{p}</p>{/each}
      <div class="actions sticky">
        <button class="primary" disabled={busy} onclick={() => send({ input: "next" })}>Next</button>
        {@render stopLink()}
      </div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "confirm"}
    {@const heading = confirmHeading(ev.warn, ev.heading)}
    <section class="card body">
      {#if heading}
        <h1>{heading}</h1>
        <div class="notice warn" role="alert">
          {#each paragraphs(ev.text) as p}<p>{p}</p>{/each}
        </div>
      {:else}
        {#each paragraphs(ev.text) as p}<p class="lead">{p}</p>{/each}
      {/if}
      <div class="actions sticky">
        <button class="primary" disabled={busy} onclick={() => send({ input: "next" })}>{ev.button}</button>
        {#if ev.doc}<button onclick={() => openGuide(ev.doc ?? "")}>Open the guide</button>{/if}
        {@render stopLink()}
      </div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "user_action"}
    <section class="card body">
      <p class="eyebrow">On your printer</p>
      <Picture src={ev.image} class="shot" />
      {#each paragraphs(ev.text) as p}<p class="lead">{p}</p>{/each}
      <div class="actions sticky">
        <button class="primary" disabled={busy} onclick={() => send({ input: "next" })}>I've done this</button>
        {@render stopLink()}
      </div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "ask"}
    <section class="card body">
      <h1>{ev.question}</h1>
      {#if ev.detail}<p class="muted small">{ev.detail}</p>{/if}
      <div class="answers" class:list={answersAsList(ev.choices)}>
        {#each ev.choices as c (c.value)}
          <button class="answer" disabled={busy} onclick={() => send({ input: "choice", value: c.value })}>
            <Picture src={c.image} class="answer-shot" />
            <span class:answer-title={c.detail}>{c.label}</span>
            {#if c.detail}<span class="muted small">{c.detail}</span>{/if}
          </button>
        {/each}
      </div>
      <div class="actions sticky">{@render stopLink()}</div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "choose_backup"}
    <section class="card body">
      <h1>Which backup should go back on the printer?</h1>
      <div class="answers list">
        {#each ev.backups as b (b.value)}
          <button class="answer" disabled={busy} onclick={() => send({ input: "choice", value: b.value })}>
            <span class="answer-title">{backupTitle(b)}</span>
            <span class="muted small">{b.detail}</span>
            {#if b.other_printer}<span class="notice warn small" role="note">{b.other_printer}</span>{/if}
          </button>
        {/each}
      </div>
      <div class="actions sticky">{@render stopLink()}</div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "ambiguous"}
    <section class="card body">
      <h1>Which printer is this?</h1>
      <p class="muted">It answers like more than one model. Pick the one you have.</p>
      <div class="answers">
        {#each ev.candidates as id (id)}
          <button class="answer" disabled={busy} onclick={() => send({ input: "choice", value: id })}>
            <PrinterTile
              photos={[session.printers.find((p) => p.id === id)?.photo ?? null]}
              name={printerName(id)}
            />
            <span>{printerName(id)}</span>
          </button>
        {/each}
      </div>
      <div class="actions sticky">{@render stopLink()}</div>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "login"}
    <section class="card body narrow">
      <h1>Sign in to your printer</h1>
      <p>
        The installer needs your printer's user name and password, or your SSH key, to {runPurpose(run?.task)}. It
        uses them only for this {runNoun(run?.task)} and never saves them.
      </p>
      {#if ev.login_help}<p>{ev.login_help}</p>{/if}
      {#if ev.password_hint && !useKey}
        <p>The password is {ev.password_hint}.</p>
      {/if}
      {#if loginRefused}
        <div class="notice danger" role="alert">
          {useKey
            ? "The printer didn't accept your SSH key for that user name. Check the name, or sign in with a password."
            : "The printer didn't accept that password. Check it and try again."}
        </div>
      {/if}
      <form onsubmit={signIn}>
        <label class="field">
          <span>User name</span>
          <input type="text" autocomplete="off" autocapitalize="off" spellcheck="false" bind:value={user} />
        </label>
        {#if ev.has_ssh_key}
          <label class="check">
            <input type="checkbox" bind:checked={useKey} /> Use my SSH key instead of a password
          </label>
        {/if}
        {#if useKey && ev.has_ssh_key}
          {#if ev.key_locked}
            <label class="field">
              <span>Key passphrase</span>
              <input
                type={showPassword ? "text" : "password"}
                autocomplete="off"
                spellcheck="false"
                bind:value={passphrase}
              />
            </label>
            <p class="muted">The passphrase you chose when you made the key. Leave it empty if your key has none.</p>
          {/if}
        {:else}
          <label class="field">
            <span>Password</span>
            <input
              type={showPassword ? "text" : "password"}
              autocomplete="off"
              spellcheck="false"
              bind:value={password}
            />
          </label>
        {/if}
        {#if !useKey || ev.key_locked}
          <label class="check">
            <input type="checkbox" bind:checked={showPassword} />
            {useKey ? "Show the passphrase" : "Show the password"}
          </label>
        {/if}
        <div class="actions sticky">
          <button class="primary" type="submit" disabled={busy || !user.trim()}>
            {signingIn ? "Signing in\u2026" : "Sign in"}
          </button>
          {@render stopLink()}
        </div>
      </form>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "sudo_password"}
    <section class="card body narrow">
      <h1>Your printer needs your password</h1>
      <p>
        You signed in with your SSH key. To {runPurpose(run?.task)}, the installer also needs the password of the {ev.user}
        account. The installer uses it only for this {runNoun(run?.task)} and never saves it.
      </p>
      {#if ev.refused}
        <div class="notice danger" role="alert">The printer didn't accept that password. Check it and try again.</div>
      {/if}
      <form onsubmit={giveSudoPassword}>
        <label class="field">
          <span>Password for {ev.user}</span>
          <input
            type={showPassword ? "text" : "password"}
            autocomplete="off"
            spellcheck="false"
            bind:value={sudoPassword}
          />
        </label>
        <label class="check">
          <input type="checkbox" bind:checked={showPassword} /> Show the password
        </label>
        <div class="actions sticky">
          <button class="primary" type="submit" disabled={busy || !sudoPassword}>Continue</button>
          {@render stopLink()}
        </div>
      </form>
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "choose_drive"}
    <section class="card body">
      <h1>Choose a USB stick</h1>
      <p>
        The installer copies {formatBytes(ev.needed_bytes)} of files onto the stick. The stick must be formatted
        as FAT32. Other files on it are left alone.
      </p>
      {#if ev.drives.length === 0}
        <div class="notice warn" role="status">{ev.message ?? "No USB stick found. Plug one in."}</div>
        <div class="actions sticky">
          <button class="primary" disabled={busy} onclick={() => send()}>Check again</button>
          {@render stopLink()}
        </div>
      {:else}
        <div class="drives" role="radiogroup" aria-label="USB sticks" use:radioKeys>
          {#each ev.drives as d (d.id)}
            <button
              class="drive"
              class:selected={drive === d.id}
              role="radio"
              aria-checked={drive === d.id}
              onclick={() => (drive = d.id)}
            >
              <svg viewBox="0 0 24 24" aria-hidden="true"
                ><rect x="7" y="2" width="10" height="7" rx="1" /><rect x="5" y="9" width="14" height="13" rx="2" /></svg
              >
              <span class="drive-name">{d.label}</span>
              <span class="muted">{formatBytes(d.size_bytes)} stick, {formatBytes(d.free_bytes)} free</span>
            </button>
          {/each}
        </div>
        <div class="actions sticky">
          <button
            class="primary"
            disabled={busy || !drive}
            onclick={() => drive && send({ input: "drive", value: drive })}>Use this stick</button
          >
          <button disabled={busy} onclick={() => send()}>Look for sticks again</button>
          {@render stopLink()}
        </div>
      {/if}
    </section>
  {:else if ev.event === "need_input" && ev.prompt === "backup"}
    {@const left = leftOutLine(ev.parts)}
    {@const room = target === "computer" ? ev.computer : ev.printer}
    {@const short = room && !(target === "computer" && otherFolder && folder.trim()) ? shortLine(room, scope, target) : null}
    {@const refused = refusalLine(ev, target, otherFolder ? folder : "")}
    <section class="card body">
      <h1>{run?.task === "backup" ? "Back up your printer" : "Back up your printer first"}</h1>
      <p class="lead">
        Saves your print history, settings and printer config. It does not include HelixScreen itself; you can
        install that again at any time.
      </p>
      <ul class="parts">
        {#each ev.parts as p (p.part)}
          {@const out = scope === "database_and_config" && p.part === "gcodes"}
          <li class:left={out}>
            <span>{partName(p.part)}</span>
            <span class="muted">{out ? notCopied(room) : partLine(p)}</span>
          </li>
        {/each}
      </ul>
      {#if refused}<div class="notice danger" role="alert">{sentence(refused)}</div>{/if}
      <form onsubmit={sendBackup}>
        <fieldset class="targets" disabled={skipBackup}>
          <legend>Where to keep it</legend>
          <label class="target" class:selected={target === "computer"}>
            <input type="radio" name="target" value="computer" bind:group={target} />
            <span class="target-name">This computer</span>
            <span class="muted small">{@render path(ev.computer.location)}</span>
            <span class="muted small">{roomLine(ev.computer, scope)}</span>
          </label>
          {#if ev.printer}
            <label class="target" class:selected={target === "printer"}>
              <input type="radio" name="target" value="printer" bind:group={target} />
              <span class="target-name">The printer</span>
              <span class="muted small">{@render path(ev.printer.location)}</span>
              <span class="muted small">{roomLine(ev.printer, scope)}</span>
            </label>
          {:else if ev.printer_note}
            <p class="muted small"><strong>Not on the printer.</strong> {sentence(ev.printer_note)}</p>
          {/if}
        </fieldset>
        {#if target === "computer" && !skipBackup}
          <label class="check">
            <input type="checkbox" bind:checked={otherFolder} /> Save it in another folder
          </label>
          {#if otherFolder}
            <label class="field">
              <span>Folder on this computer</span>
              <input type="text" autocomplete="off" spellcheck="false" placeholder={ev.computer.location} bind:value={folder} />
            </label>
          {/if}
        {/if}
        {#if left && !skipBackup}
          <label class="check">
            <input
              type="checkbox"
              checked={scope === "database_and_config"}
              onchange={(e) => (scope = e.currentTarget.checked ? "database_and_config" : "all")}
            /> Only print history, settings and config
          </label>
          <p class="muted small indent">{left}</p>
        {/if}
        {#if short && !skipBackup}
          <div class="notice warn" role="status">
            <p>{short}</p>
            {#if left && scope === "all" && fits(room, "database_and_config")}
              <p>History, settings and config alone fit there.</p>
            {/if}
          </div>
        {/if}
        <!-- A backup run has nothing to continue to without its backup. -->
        {#if run?.task !== "backup"}
          <label class="check skip">
            <input type="checkbox" bind:checked={skipBackup} /> Continue without a backup
          </label>
        {/if}
        {#if skipBackup}
          <div class="notice warn" role="status">
            Nothing is copied. Your print history, settings and config can't be put back later.
          </div>
        {/if}
        <div class="actions sticky">
          <button class="primary" type="submit" disabled={busy || !canSend(ev, target, scope, skipBackup, otherFolder ? folder : "")}>
            {skipBackup ? "Continue without a backup" : "Back up"}
          </button>
          {@render stopLink()}
        </div>
      </form>
    </section>
  {:else if ev.event === "progress"}
    {@const warning = run?.committed
      ? progressWarning(run.step_kind ?? null, shownBusy ? busyWords(shownBusy) : ev.title, shownBusy?.usually_s ?? null, run.task)
      : null}
    <section class="card body">
      {#if shownBusy}
        <BusyView busy={shownBusy} />
      {:else}
        <h1>{ev.title}</h1>
        {#if ev.detail}<p class="muted">{ev.detail}</p>{/if}
      {/if}
      <!-- Nothing on the printer changes before the point of no return, so no warning until then. -->
      {#if warning}
        <div class="notice warn" role="status">{warning}</div>
      {/if}
      {#if shownBusy?.can_stop}
        {@const stopping = stopAsked || shownBusy.stopping}
        <div class="actions">
          <button class="link" disabled={stopping} onclick={stopWorking}>
            {stopping ? "Stopping\u2026" : `Stop the ${runNoun(run?.task)}`}
          </button>
        </div>
      {:else if stopAsked}
        <p class="muted" role="status">It was too late to stop: the printer is already being changed.</p>
      {/if}
    </section>
  {:else if ev.event === "done"}
    {@const finish = finishScreen(
      run?.done_kind ?? null,
      run?.done_note ?? null,
      run ? printerWord(run) : "printer",
      run?.updated_to ?? null,
      run?.finish_notes ?? [],
      run?.task ?? "install",
      run?.restores_to ?? null,
      run?.restarted ?? false,
      run?.running ?? false,
    )}
    <section class="card body done">
      <div class="badge ok" aria-hidden="true">
        <svg viewBox="0 0 24 24"><path d="M5 12.5l4.5 4.5L19 7.5" /></svg>
      </div>
      <h1>{finish.heading}</h1>
      {#each finish.lines as line, i}
        <p class:lead={i === 0}>{line}</p>
      {/each}
      {@render folderBox(finish.folder)}
      {#each finish.warnings as warning}
        <div class="notice warn" role="status">{warning}</div>
      {/each}
      <div class="actions sticky">
        <button class="primary" onclick={onexit}>Finish</button>
      </div>
    </section>
  {:else if ev.event === "refused"}
    <section class="card body">
      {#if ev.cancelled}
        <h1>{stoppedHeading(run?.task)}</h1>
        {#each unchangedLines(run?.finish_notes ?? []) as line, i}<p class:lead={i === 0}>{line}</p>{/each}
        {@render folderBox(noteFolder(run?.finish_notes ?? []))}
      {:else}
        <h1>{refusedHeading(run?.task, run?.step_kind ?? null, run?.fixable)}</h1>
        <p class="lead">Why: {sentence(ev.reason)}</p>
        {#each unchangedLines(run?.finish_notes ?? []) as line}<p>{line}</p>{/each}
        {@render folderBox(noteFolder(run?.finish_notes ?? []))}
        {#if cannot}<p>The install guide shows how to do it by hand.</p>{/if}
      {/if}
      <div class="actions sticky">
        {#if !ev.cancelled}
          <button class:primary={!cannot} disabled={busy} onclick={startAgain}>
            Try again
          </button>
        {/if}
        <button
          class:primary={!ev.cancelled && cannot}
          onclick={() => openGuide(ev.doc)}>Open the install guide</button
        >
        <button onclick={onexit}>Back to printers</button>
      </div>
    </section>
  {:else if ev.event === "failed" && !ev.committed}
    <section class="card body">
      <h1>The {runNoun(run?.task)} stopped</h1>
      {#each unchangedLines(run?.finish_notes ?? []) as line, i}<p class:lead={i === 0}>{line}</p>{/each}
      <p class="muted">What happened: {sentence(ev.reason)}</p>
      {#if ev.help && !isUrl(ev.help)}<p class="help-text">{ev.help}</p>{/if}
      <div class="actions sticky">
        <button class="primary" disabled={busy} onclick={() => send()}>Try again</button>
        <button onclick={() => openGuide(isUrl(ev.help) ? ev.help : (run?.guide ?? ""))}>
          Open the install guide
        </button>
        <button class="link" onclick={onexit}>Back to printers</button>
      </div>
      {@render byHand()}
    </section>
  {:else if ev.event === "failed" && run}
    <Recovery event={ev} {run} {busy} onretry={() => send()} {onexit} />
    {@render byHand()}
  {/if}
</div>

<style>
  .run {
    display: grid;
    gap: 1rem;
  }
  .strip {
    display: flex;
    align-items: center;
    gap: 1rem;
  }
  .who {
    flex: 1;
    min-width: 0;
  }
  .steps-for {
    font-size: 0.85rem;
  }
  .printer {
    font-weight: 700;
    font-size: 1.1rem;
  }
  .steps {
    display: flex;
    gap: 4px;
    flex: 0 1 320px;
  }
  .steps span {
    flex: 1;
    height: 6px;
    border-radius: 3px;
    background: var(--border);
  }
  .steps span.done {
    background: var(--accent);
  }
  .steps span.now {
    background: var(--accent);
    opacity: 0.45;
  }
  .body {
    padding: 2rem;
  }
  .narrow {
    max-width: 560px;
  }
  .lead {
    font-size: 1.1rem;
  }
  .eyebrow {
    text-transform: uppercase;
    letter-spacing: 0.06em;
    font-size: 0.8rem;
    font-weight: 700;
    color: var(--accent);
  }
  .body :global(.shot) {
    display: block;
    max-width: 100%;
    max-height: 300px;
    border-radius: var(--radius-sm);
    margin-bottom: 1.25rem;
    border: 1px solid var(--border);
  }
  .answers {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(190px, 1fr));
    gap: 0.75rem;
    margin-top: 1rem;
  }
  .answer {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.6rem;
    padding: 1rem;
    text-align: center;
  }
  .answers.list {
    grid-template-columns: 1fr;
  }
  .answers.list .answer {
    align-items: flex-start;
    gap: 0.2rem;
    text-align: left;
    font-weight: normal;
  }
  .folder {
    display: block;
    padding: 0.5rem 0.75rem;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    font-family: var(--mono);
    font-size: 0.85rem;
    user-select: all;
    overflow-wrap: anywhere;
  }
  .answer-title {
    font-weight: 600;
  }
  .answer :global(.answer-shot) {
    max-width: 100%;
    max-height: 140px;
    border-radius: 6px;
  }
  .check {
    display: flex;
    gap: 0.5rem;
    align-items: center;
  }
  /* A field after a checkbox gets the space a field leaves below itself. */
  .check + .field {
    margin-top: 1rem;
  }
  .drives {
    display: grid;
    gap: 0.5rem;
    margin-top: 1rem;
  }
  .drive {
    display: grid;
    grid-template-columns: 32px 1fr auto;
    align-items: center;
    gap: 0.75rem;
    text-align: left;
    font-weight: 400;
  }
  .drive svg {
    width: 28px;
    height: 28px;
    fill: none;
    stroke: var(--text-muted);
    stroke-width: 1.6;
  }
  .drive.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 2px var(--accent);
    background: var(--accent-soft);
  }
  .drive-name {
    font-weight: 600;
  }
  .badge {
    width: 56px;
    height: 56px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    margin-bottom: 1rem;
  }
  .badge.ok {
    background: var(--ok-soft);
  }
  .badge svg {
    width: 30px;
    height: 30px;
    fill: none;
    stroke: var(--ok);
    stroke-width: 2.5;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
  .parts {
    list-style: none;
    padding: 0;
    margin: 1rem 0;
    display: grid;
    gap: 0.35rem;
  }
  .parts li {
    display: flex;
    justify-content: space-between;
    gap: 1rem;
    padding: 0.3rem 0.75rem;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
  }
  .parts li.left {
    color: var(--text-muted);
  }
  .parts li.left span:first-child {
    text-decoration: line-through;
  }
  .open-folder {
    display: flex;
    gap: 0.75rem;
    align-items: center;
    margin: 0.5rem 0 0.75rem;
  }
  .targets {
    border: 0;
    padding: 0;
    margin: 0 0 1rem;
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    gap: 0.75rem;
  }
  .targets legend {
    font-weight: 600;
    margin-bottom: 0.5rem;
  }
  .target {
    display: grid;
    align-content: start;
    gap: 0.2rem;
    padding: 0.75rem 1rem;
    border: 1px solid var(--control-border);
    border-radius: var(--radius-sm);
    cursor: pointer;
    overflow-wrap: anywhere;
  }
  .target input {
    justify-self: start;
  }
  .target.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 2px var(--accent);
    background: var(--accent-soft);
  }
  .target-name {
    font-weight: 600;
  }
  .indent {
    margin: 0.25rem 0 0.75rem 1.6rem;
  }
  .skip {
    margin-top: 1rem;
  }
  /* Help can hold a command on its own line. */
  .help-text {
    white-space: pre-line;
  }
</style>
