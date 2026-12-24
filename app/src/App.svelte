<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount } from "svelte";
  import { slide } from "svelte/transition";
  import { active, explain, locale, t } from "./i18n";
  import Icon from "./Icon.svelte";
  import SettingsView from "./SettingsView.svelte";
  import logo from "./logo_cyan.png";
  import type { Info, ReceiveStatus, Receiver, Settings, Source, Sources } from "./types";

  let state = $state("idle");
  let settings = $state<Settings | null>(null);
  let sources = $state<Sources>({ displays: [], windows: [], current: { kind: "display", index: 0 }, extend_ready: false });
  let receivers = $state<Receiver[]>([]);
  let current = $state<Receiver | null>(null); // the device being mirrored to
  let info = $state<Info | null>(null); // what the running mirror shares
  let incoming = $state<ReceiveStatus>({ name: "", device: null, error: null });
  let tab = $state<"send" | "receive">("send");
  let scanning = $state(false);
  let switching = $state(false);
  let showSettings = $state(false);
  let showApps = $state(false);
  let notice = $state(""); // code of a command that failed without ending the mirror
  let pin = $state("");
  let asks = $state(0); // PIN requests in this attempt; more than one means the first code expired
  let main: HTMLElement;

  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const ms = (n: number) => (settings?.animations === false || calm.matches ? 0 : n);

  const streaming = $derived(state === "streaming");
  const busy = $derived(state === "connecting" || streaming);
  const error = $derived(state.startsWith("error:") ? state.slice(6) : "");
  const problem = $derived(error || notice || (tab === "receive" ? (incoming.error ?? "") : ""));
  const paused = $derived(streaming && !!info?.paused);
  const src = $derived(sources.current);
  const app = $derived(src.kind === "window" ? sources.windows.find((w) => w.id === src.id) : undefined);
  const display = $derived(src.kind === "display" ? sources.displays.find((d) => d.index === src.index) : undefined);
  const target = $derived(receivers.find((r) => r.id === settings?.last_device) ?? (receivers.length === 1 ? receivers[0] : undefined));

  const fileName = $derived(src.kind === "file" ? (src.path.split(/[\\/]/).pop() ?? src.path) : "");
  let showExtend = $state(false);
  let installing = $state(false);
  const sourceName = $derived(
    src.kind === "audio" ? $t("source.audioOnly")
    : src.kind === "file" ? fileName
    : src.kind === "extend" ? $t("source.extend")
    : src.kind === "window" ? (app?.title ?? $t("source.closedWindow"))
    : $t("source.display", { n: src.index + 1 }),
  );
  // The backend names displays and audio in English; the selected source is the same thing, translated.
  const title = $derived(
    tab === "receive" ? (incoming.device ?? incoming.name)
    : streaming && info && src.kind === "window" ? info.source
    : sourceName,
  );
  const px = (w: number, h: number) => `${w} × ${h}`;
  const size = $derived(
    streaming && info ? (info.width ? px(info.width, info.height) : "") : display ? px(display.width, display.height) : (app?.exe ?? ""),
  );
  const status = $derived(
    tab === "receive"
      ? !settings?.receive ? "" : incoming.device ? $t("receive.connected", { name: incoming.device }) : $t("receive.waiting")
    : state === "connecting" ? $t("status.connecting", { name: current?.name ?? "" })
    : paused ? $t("status.paused", { name: current?.name ?? "" })
    : streaming ? (size ? $t("status.to", { size, name: current?.name ?? "" }) : $t("status.toOnly", { name: current?.name ?? "" }))
    : size || $t("status.ready"),
  );
  const lit = $derived(tab === "receive" ? !!incoming.device : streaming && !paused);
  const same = (a: Source, b: Source) => JSON.stringify(a) === JSON.stringify(b);
  const connected = (r: Receiver) => streaming && r.id === current?.id;

  $effect(() => {
    if (!settings) return;
    const d = document.documentElement.dataset;
    d.theme = settings.theme;
    d.accent = settings.accent;
    d.density = settings.density;
    d.motion = settings.animations ? "on" : "off";
    locale.set(settings.language);
  });

  $effect(() => {
    document.documentElement.lang = $active;
    invoke("set_tray_labels", {
      open: $t("tray.open"),
      quit: $t("tray.quit"),
      tooltip: $t(streaming ? "tray.streaming" : "tray.idle"),
    }).catch(() => {});
  });

  async function scan() {
    scanning = true;
    try { receivers = await invoke<Receiver[]>("list_receivers"); } finally { scanning = false; }
  }

  const loadSources = async () => { sources = await invoke<Sources>("list_sources"); };

  /** Runs a command and shows why it failed, if it did. */
  async function attempt(cmd: string, args: Record<string, unknown>) {
    notice = "";
    try { return await invoke(cmd, args); } catch (e) { notice = String(e); }
  }

  async function start(r: Receiver, p?: string) {
    current = r;
    pin = "";
    notice = "";
    try {
      await invoke("start_mirror", { id: r.id, pin: p ?? null });
      if (settings) settings = await invoke<Settings>("get_settings");
    } catch (e) { if (state === "idle") state = `error:${e}`; }
  }

  const stop = () => invoke("stop_mirror");

  async function setUpExtend() {
    installing = true;
    try {
      await attempt("set_display_driver", { install: true });
      await loadSources();
    } finally {
      installing = false;
    }
  }

  async function pickMedia() {
    const path = await invoke<string | null>("pick_media");
    if (path) await pick({ kind: "file", path });
  }

  async function pick(source: Source) {
    if (switching || same(source, src)) return;
    switching = true;
    await attempt("set_source", { source });
    await loadSources();
    switching = false;
  }

  async function save(patch: Partial<Settings>) {
    if (!settings) return;
    const saved = await attempt("set_settings", { settings: { ...$state.snapshot(settings), ...patch } });
    if (saved) settings = saved as Settings;
  }

  function setVolume(v: number) {
    if (!settings) return;
    settings.volume = v;
    invoke("set_volume", { volume: v });
    if (settings.muted) setMute(false);
  }

  function setMute(muted: boolean) {
    if (!settings) return;
    settings.muted = muted;
    invoke("set_mute", { muted });
  }

  onMount(() => {
    invoke<string>("current_state").then((s) => (state = s));
    invoke<Settings>("get_settings").then((s) => (settings = s));
    invoke<ReceiveStatus>("receive_status").then((s) => { incoming = s; if (s.device) tab = "receive"; });
    loadSources();
    scan();
    const un = [
      listen<string>("mirror-state", (e) => {
        state = e.payload;
        if (state === "needs-pin") { asks++; showSettings = false; tab = "send"; }
        else if (state !== "connecting") asks = 0;
        if (state === "idle" || state.startsWith("error:")) { info = null; loadSources(); scan(); }
      }),
      listen<Info>("mirror-info", (e) => { info = e.payload; }),
      listen<ReceiveStatus>("receive-status", (e) => { incoming = e.payload; }),
    ];
    // Windows come and go while the popup is hidden.
    const shown = () => loadSources();
    window.addEventListener("focus", shown);
    const fit = new ResizeObserver(() => invoke("fit_height", { height: main.offsetHeight }));
    fit.observe(main);
    return () => {
      un.forEach((u) => u.then((f) => f()));
      window.removeEventListener("focus", shown);
      fit.disconnect();
    };
  });
</script>

{#snippet tick(on: boolean)}
  <span class={["tick", { on }]}><Icon name="check" /></span>
{/snippet}

{#snippet row(icon: "display" | "audio", text: string, detail: string, source: Source)}
  <li>
    <button class="row" aria-pressed={same(source, src)} disabled={switching} onclick={() => pick(source)}>
      <Icon name={icon} /><span class="name">{text}</span><small>{detail}</small>{@render tick(same(source, src))}
    </button>
  </li>
{/snippet}

{#snippet alert()}
  {#if problem}
    {@const why = explain($t, problem)}
    <p class="err" role="alert">
      {why.text}
      {#if error}{$t("error.retry")}{/if}
      {#if why.detail}<small>{why.detail}</small>{/if}
    </p>
  {/if}
{/snippet}

<main bind:this={main}>
  {#if showSettings && settings}
    <SettingsView {settings} {save} back={() => (showSettings = false)}
      removeDriver={sources.extend_ready ? async () => { await attempt("set_display_driver", { install: false }); await loadSources(); } : undefined} />
    {@render alert()}
  {:else if state === "needs-pin"}
    <form onsubmit={(e) => { e.preventDefault(); if (current && pin.length === 4) start(current, pin); }}>
      <h1>{$t("pair.title", { name: current?.name ?? "" })}</h1>
      <p>{asks > 1 ? $t("pair.again") : $t("pair.first")}</p>
      <!-- svelte-ignore a11y_autofocus -->
      {#key asks}
        <div class={{ shake: asks > 1 }}>
          <input class="pin" bind:value={pin} oninput={() => (pin = pin.replace(/\D/g, ""))} inputmode="numeric" maxlength="4" placeholder="0000" aria-label={$t("pair.pin")} autofocus />
        </div>
      {/key}
      <div class="actions">
        <button type="button" class="button" onclick={stop}>{$t("pair.cancel")}</button>
        <button class="button primary" disabled={pin.length !== 4}>{$t("pair.confirm")}</button>
      </div>
    </form>
  {:else}
    <header>
      <span class={["glyph", { wait: state === "connecting", live: lit }]} aria-hidden="true">
        <img class="waves" src={logo} alt="" /><img class="screen" src={logo} alt="" />
      </span>
      <div class="now">
        <h1 {title}>{title || "Lorikeet"}</h1>
        <p aria-live="polite">{status}</p>
      </div>
      <button class="icon-btn" aria-label={$t("settings.open")} title={$t("settings.open")} onclick={() => { notice = ""; showSettings = true; }}><Icon name="settings" /></button>
    </header>

    <div class="seg tabs" role="group" aria-label={$t("tab.label")}>
      <button aria-pressed={tab === "send"} onclick={() => (tab = "send")}>{$t("tab.send")}</button>
      <button aria-pressed={tab === "receive"} onclick={() => (tab = "receive")}>{$t("tab.receive")}</button>
    </div>

    {@render alert()}

    {#if tab === "receive"}
      <div class="group">
        <label class="row switchrow">
          <Icon name="phone" /><span class="name wrap">{$t("receive.toggle")}</span>
          <input type="checkbox" role="switch" checked={!!settings?.receive}
            onchange={(e) => { const on = e.currentTarget.checked; e.currentTarget.checked = !!settings?.receive; save({ receive: on }); }} />
        </label>
      </div>
      {#if settings?.receive}
        <p>{$t("receive.how", { name: incoming.name })}</p>
        <p>{$t("receive.warning")}</p>
        {#if incoming.device}
          <button class="button" onclick={() => attempt("receive_disconnect", {})}>{$t("receive.disconnect")}</button>
        {/if}
      {:else}
        <p>{$t("receive.off")}</p>
      {/if}
    {:else}
      <section aria-labelledby="from">
        <h2 id="from">{$t("source.heading")}</h2>
        <ul class="group">
          {#each sources.displays as d (d.index)}
            {@render row("display", $t("source.display", { n: d.index + 1 }), px(d.width, d.height), { kind: "display", index: d.index })}
          {/each}
          <li>
            <button class="row" aria-expanded={showApps} aria-pressed={src.kind === "window"} onclick={() => { showApps = !showApps; if (showApps) loadSources(); }}>
              <Icon name="app" /><span class="name">{$t("source.application")}</span>
              <small>{src.kind === "window" ? (app?.exe || app?.title || $t("source.closed")) : ""}</small>
              <span class={["tick chev", { open: showApps }]}><Icon name="chevron" /></span>
            </button>
            {#if showApps}
              <ul class="apps" transition:slide={{ duration: ms(140) }}>
                {#each sources.windows as w (w.id)}
                  <li>
                    <button class="row" aria-pressed={same({ kind: "window", id: w.id }, src)} disabled={w.minimized || switching}
                      title={w.minimized ? $t("source.minimisedHint") : w.title} onclick={() => pick({ kind: "window", id: w.id })}>
                      <span class="name">{w.title}</span><small>{w.minimized ? $t("source.minimised") : w.exe}</small>{@render tick(same({ kind: "window", id: w.id }, src))}
                    </button>
                  </li>
                {:else}
                  <li class="empty">{$t("source.noWindows")}</li>
                {/each}
              </ul>
            {/if}
          </li>
          {@render row("audio", $t("source.audioOnly"), "", { kind: "audio" })}
          <li>
            {#if sources.extend_ready}
              <button class="row" aria-pressed={src.kind === "extend"} disabled={switching} onclick={() => pick({ kind: "extend" })}>
                <Icon name="extend" /><span class="name">{$t("source.extend")}</span><small></small>{@render tick(src.kind === "extend")}
              </button>
            {:else}
              <button class="row" aria-expanded={showExtend} onclick={() => { showExtend = !showExtend; loadSources(); }}>
                <Icon name="extend" /><span class="name">{$t("source.extend")}</span><small>{$t("source.extendSetUp")}</small><span class="tick"></span>
              </button>
              {#if showExtend}
                <p class="hint">{$t("source.extendHelp")}</p>
                <button class="button setup" disabled={installing} onclick={setUpExtend}>{$t(installing ? "source.extendInstalling" : "source.extendInstall")}</button>
              {/if}
            {/if}
          </li>
          <li>
            <button class="row" aria-pressed={src.kind === "file"} disabled={switching} onclick={pickMedia}>
              <Icon name="media" /><span class="name">{$t("source.media")}</span><small title={fileName}>{fileName}</small>{@render tick(src.kind === "file")}
            </button>
          </li>
        </ul>
      </section>

      <section aria-labelledby="to">
        <div class="head">
          <h2 id="to">{$t("devices.heading")}</h2>
          <button class={["icon-btn", { spin: scanning }]} aria-label={$t("devices.refresh")} title={$t("devices.refresh")} disabled={scanning} onclick={scan}><Icon name="refresh" /></button>
        </div>
        <ul class="group">
          {#each receivers as r (r.id)}
            <li>
              <button class="row" aria-pressed={connected(r)} disabled={busy} title={r.model} onclick={() => start(r)}>
                <Icon name="tv" /><span class="name">{r.name}</span><small>{connected(r) ? $t("devices.connected") : r.paired ? $t("devices.paired") : $t("devices.needsPin")}</small>{@render tick(connected(r))}
              </button>
            </li>
          {:else}
            <li class="empty">{scanning ? $t("devices.looking") : $t("devices.none")}</li>
          {/each}
        </ul>
      </section>

      <footer>
        <div class="transport">
          {#if busy}
            <button class="button stop" onclick={stop}>{$t("transport.stop")}</button>
          {:else}
            <button class="button primary" disabled={!target} title={target?.name} onclick={() => target && start(target)}>{target ? $t("transport.startOn", { name: target.name }) : $t("transport.start")}</button>
          {/if}
          <button class="icon-btn" aria-label={$t(paused ? "transport.resume" : "transport.pause")} title={$t(paused ? "transport.resume" : "transport.pause")} disabled={!streaming} onclick={() => attempt("pause_mirror", { paused: !paused })}>
            <Icon name={paused ? "play" : "pause"} />
          </button>
          <button class="icon-btn tog" aria-label={$t("transport.cursor")} title={$t("transport.cursor")} aria-pressed={!!settings?.show_cursor} onclick={() => save({ show_cursor: !settings?.show_cursor })}>
            <Icon name="cursor" />
          </button>
          <button class="icon-btn" aria-label={`${$t("transport.audio")}: ${$t(settings?.share_audio ? "audio.tv" : "audio.pc")}`} title={`${$t("transport.audio")}: ${$t(settings?.share_audio ? "audio.tv" : "audio.pc")}`} onclick={() => save({ share_audio: !settings?.share_audio })}>
            <Icon name={settings?.share_audio ? "tv" : "display"} />
          </button>
        </div>

        {#if settings?.share_audio}
          <div class="volume">
            <button class="icon-btn" aria-label={$t("volume.mute")} title={$t(settings.muted ? "volume.unmute" : "volume.mute")} aria-pressed={settings.muted} onclick={() => setMute(!settings?.muted)}>
              <Icon name={settings.muted ? "muted" : "speaker"} />
            </button>
            <input type="range" min="0" max="100" aria-label={$t("volume.label")} value={settings.volume} style:--v={`${settings.muted ? 0 : settings.volume}%`}
              oninput={(e) => setVolume(e.currentTarget.valueAsNumber)} />
            <output>{settings.muted ? $t("volume.muted") : `${settings.volume}%`}</output>
          </div>
        {/if}
        {#if streaming && info}
          <p>{$t("status.stats", { fps: info.fps, mbit: new Intl.NumberFormat($active, { maximumFractionDigits: 1 }).format(info.bitrate_kbps / 1000) })}</p>
        {/if}
      </footer>
    {/if}
  {/if}
</main>

<style>
  main { display: flex; flex-direction: column; gap: var(--gap); padding: 16px; }
  h1 { font: 600 16px/1.3 "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  form h1 { white-space: normal; }

  /* The logo is the status light: waves dim when idle, travelling while connecting, lit
     while a picture is on the other screen. */
  header { display: flex; align-items: center; gap: 12px; margin-right: -8px; }
  .glyph { position: relative; flex: none; width: 56px; height: 31px; }
  .glyph img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; }
  .screen { mask: linear-gradient(90deg, transparent 21.5%, #000 0 78.5%, transparent 0); }
  .waves { mask: linear-gradient(90deg, #000 21.5%, transparent 0 78.5%, #000 0); opacity: .3; transition: opacity .2s; }
  .live .waves { opacity: 1; }
  .wait .waves { opacity: 1; animation: out 1.2s steps(4, jump-none) infinite; }
  @keyframes out { from { clip-path: inset(0 22%); } to { clip-path: inset(0 0); } }
  .now { min-width: 0; flex: 1; }

  .tabs button { flex: 1; }

  section { display: flex; flex-direction: column; gap: 6px; }
  .head { display: flex; align-items: center; justify-content: space-between; margin: -7px -8px -7px 0; }
  .spin :global(svg) { animation: turn 1s linear infinite; }
  @keyframes turn { to { rotate: 1turn; } }

  .group { background: var(--surface); border: 1px solid var(--line); border-radius: 8px; padding: 4px; }
  .row { display: flex; align-items: center; gap: 10px; width: 100%; min-height: var(--row); padding: 4px 8px; border-radius: 5px; text-align: left; }
  button.row:hover:not(:disabled) { background: var(--hover); }
  .row:disabled { color: var(--dim); }
  .row :global(svg) { flex: none; color: var(--dim); }
  .name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .wrap { white-space: normal; }
  .switchrow { cursor: pointer; }
  .row small { flex: none; max-width: 40%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .tick { display: grid; place-items: center; flex: none; width: 18px; visibility: hidden; }
  .tick.on { visibility: visible; }
  .tick.on :global(svg) { color: var(--accent); }
  .chev { visibility: visible; transition: rotate .15s; }
  .chev.open { rotate: 90deg; }
  .apps { max-height: 190px; padding-left: 30px; overflow: auto; scrollbar-width: thin; }
  .empty { padding: 8px; color: var(--dim); }
  .hint { margin: 0; padding: 0 8px 8px 38px; color: var(--dim); font-size: 12px; overflow-wrap: anywhere; }
  .setup { margin: 0 8px 8px 38px; }
  .err { color: var(--bad); }
  .err small { display: block; overflow-wrap: anywhere; }

  footer { display: flex; flex-direction: column; gap: 6px; margin: 0 -16px -16px; padding: 12px 16px; border-top: 1px solid var(--line); background: var(--surface); }
  .transport { display: flex; align-items: center; gap: 2px; }
  .transport .button { flex: 1; min-width: 0; margin-right: 6px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .tog[aria-pressed="true"] { color: var(--accent); }

  .volume { display: flex; align-items: center; gap: 8px; margin-left: -8px; }
  output { min-width: 40px; text-align: right; color: var(--dim); font-size: 12px; font-variant-numeric: tabular-nums; }
  input[type="range"] { appearance: none; flex: 1; min-width: 0; height: 20px; margin: 0; background: none; cursor: pointer; }
  input[type="range"]::-webkit-slider-runnable-track { height: 4px; border-radius: 2px; background: linear-gradient(90deg, var(--accent) var(--v), var(--line) 0); }
  input[type="range"]::-webkit-slider-thumb { appearance: none; width: 14px; height: 14px; margin-top: -5px; border-radius: 50%; background: var(--accent); border: 3px solid var(--surface); box-shadow: 0 0 0 1px var(--line); }

  .shake { animation: shake .3s; }
  @keyframes shake { 25% { translate: -6px; } 75% { translate: 6px; } }
  form { display: flex; flex-direction: column; gap: var(--gap); }
  .pin { width: 100%; padding: 10px 10px 10px calc(10px + .5em); font-size: 28px; letter-spacing: .5em; text-align: center; background: var(--surface); border: 1px solid var(--line); border-bottom: 2px solid var(--accent); border-radius: 6px; font-variant-numeric: tabular-nums; }
  .actions { display: flex; justify-content: flex-end; flex-wrap: wrap; gap: 8px; }
</style>
