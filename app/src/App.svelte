<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";
  import SettingsView from "./SettingsView.svelte";
  import logo from "./logo_cyan.png";
  import type { Info, Receiver, Settings, Source, Sources } from "./types";

  let state = $state("idle");
  let settings = $state<Settings | null>(null);
  let sources = $state<Sources>({ displays: [], windows: [], current: { kind: "display", index: 0 } });
  let receivers = $state<Receiver[]>([]);
  let current = $state<Receiver | null>(null); // the device being mirrored to
  let info = $state<Info | null>(null); // what the running mirror shares
  let scanning = $state(false);
  let switching = $state(false);
  let showSettings = $state(false);
  let showApps = $state(false);
  let notice = $state(""); // a command that failed without ending the mirror
  let pin = $state("");
  let asks = $state(0); // PIN requests in this attempt; more than one means the first code expired
  let main: HTMLElement;

  const streaming = $derived(state === "streaming");
  const busy = $derived(state === "connecting" || streaming);
  const error = $derived(state.startsWith("error:") ? state.slice(6) : "");
  const paused = $derived(streaming && !!info?.paused);
  const src = $derived(sources.current);
  const app = $derived(src.kind === "window" ? sources.windows.find((w) => w.id === src.id) : undefined);
  const display = $derived(src.kind === "display" ? sources.displays.find((d) => d.index === src.index) : undefined);
  const target = $derived(receivers.find((r) => r.id === settings?.last_device) ?? (receivers.length === 1 ? receivers[0] : undefined));

  const title = $derived(
    streaming && info ? info.source
    : src.kind === "audio" ? "Audio only"
    : src.kind === "window" ? (app?.title ?? "Closed window")
    : `Display ${src.index + 1}`,
  );
  const px = (w: number, h: number) => `${w} × ${h}`;
  const size = $derived(
    streaming && info ? (info.width ? px(info.width, info.height) : "") : display ? px(display.width, display.height) : (app?.exe ?? ""),
  );
  const status = $derived(
    state === "connecting" ? `Connecting to ${current?.name}…`
    : paused ? `Paused on ${current?.name}`
    : streaming ? [size, `to ${current?.name}`].filter(Boolean).join(" ")
    : size || "Ready to share",
  );
  const same = (a: Source, b: Source) => JSON.stringify(a) === JSON.stringify(b);

  const connected = (r: Receiver) => streaming && r.id === current?.id;

  $effect(() => {
    if (!settings) return;
    const d = document.documentElement.dataset;
    d.theme = settings.theme;
    d.accent = settings.accent;
    d.density = settings.density;
  });

  async function scan() {
    scanning = true;
    try { receivers = await invoke<Receiver[]>("list_receivers"); } finally { scanning = false; }
  }

  const loadSources = async () => { sources = await invoke<Sources>("list_sources"); };

  /** Runs a command and shows why it failed, if it did. */
  async function attempt(cmd: string, args: Record<string, unknown>) {
    notice = "";
    try { return await invoke(cmd, args); } catch (e) { notice = `${e}.`; }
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
    loadSources();
    scan();
    const un = [
      listen<string>("mirror-state", (e) => {
        state = e.payload;
        if (state === "needs-pin") { asks++; showSettings = false; }
        else if (state !== "connecting") asks = 0;
        if (state === "idle" || state.startsWith("error:")) { info = null; loadSources(); scan(); }
      }),
      listen<Info>("mirror-info", (e) => { info = e.payload; }),
    ];
    // Windows come and go while the popup is hidden.
    window.addEventListener("focus", loadSources);
    const fit = new ResizeObserver(() => invoke("fit_height", { height: main.offsetHeight }));
    fit.observe(main);
    return () => {
      un.forEach((u) => u.then((f) => f()));
      window.removeEventListener("focus", loadSources);
      fit.disconnect();
    };
  });
</script>

{#snippet row(icon: "display" | "audio", text: string, detail: string, source: Source)}
  <li>
    <button class="row" aria-pressed={same(source, src)} disabled={switching} onclick={() => pick(source)}>
      <Icon name={icon} /><span class="name">{text}</span><small>{detail}</small>
    </button>
  </li>
{/snippet}

{#snippet planned(icon: "extend" | "media", text: string, why: string)}
  <li title={why}>
    <button class="row" disabled aria-label={`${text}, planned. ${why}`}>
      <Icon name={icon} /><span class="name">{text}</span><small>Planned</small>
    </button>
  </li>
{/snippet}

<main bind:this={main}>
  {#if showSettings && settings}
    <SettingsView {settings} {save} back={() => (showSettings = false)} />
    {#if notice}<p class="err" role="alert">{notice}</p>{/if}
  {:else if state === "needs-pin"}
    <form onsubmit={(e) => { e.preventDefault(); if (current && pin.length === 4) start(current, pin); }}>
      <h1>Enter the code on {current?.name}</h1>
      <p>{asks > 1 ? "Apple TV asked again. Enter the new code now shown on the TV." : "Type the 4-digit PIN shown on the TV."}</p>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="pin" bind:value={pin} oninput={() => (pin = pin.replace(/\D/g, ""))} inputmode="numeric" maxlength="4" placeholder="0000" aria-label="PIN" autofocus />
      <div class="actions">
        <button type="button" class="quiet" onclick={stop}>Cancel</button>
        <button class="go" disabled={pin.length !== 4}>Pair</button>
      </div>
    </form>
  {:else}
    <header>
      <span class={["glyph", { wait: state === "connecting", live: streaming && !paused }]} aria-hidden="true">
        <img class="waves" src={logo} alt="" /><img class="screen" src={logo} alt="" />
      </span>
      <div class="now">
        <h1 {title}>{title}</h1>
        <p aria-live="polite">{status}</p>
      </div>
    </header>

    <div class="transport">
      {#if busy}
        <button class="go stop" onclick={stop}>Stop</button>
      {:else}
        <button class="go" disabled={!target} onclick={() => target && start(target)}>{target ? `Start on ${target.name}` : "Start"}</button>
      {/if}
      <button class="icon-btn" aria-label={paused ? "Resume" : "Pause"} title={paused ? "Resume" : "Pause"} disabled={!streaming} onclick={() => attempt("pause_mirror", { paused: !paused })}>
        <Icon name={paused ? "play" : "pause"} />
      </button>
      <button class="icon-btn tog" aria-label="Show mouse pointer" title="Show mouse pointer" aria-pressed={!!settings?.show_cursor} onclick={() => save({ show_cursor: !settings?.show_cursor })}>
        <Icon name="cursor" />
      </button>
      <button class="icon-btn tog" aria-label="Share audio" title="Share audio" aria-pressed={!!settings?.share_audio} onclick={() => save({ share_audio: !settings?.share_audio })}>
        <Icon name="audio" />
      </button>
    </div>

    {#if settings}
      <div class={["volume", { off: !settings.share_audio }]}>
        <button class="icon-btn" aria-label="Mute" title={settings.muted ? "Unmute" : "Mute"} aria-pressed={settings.muted} disabled={!settings.share_audio} onclick={() => setMute(!settings?.muted)}>
          <Icon name={settings.muted ? "muted" : "speaker"} />
        </button>
        <input type="range" min="0" max="100" aria-label="Volume on the TV" value={settings.volume} disabled={!settings.share_audio}
          style:--v={`${settings.muted ? 0 : settings.volume}%`} oninput={(e) => setVolume(e.currentTarget.valueAsNumber)} />
        <output>{settings.muted ? "Muted" : `${settings.volume}%`}</output>
      </div>
    {/if}

    {#if error || notice}
      <p class="err" role="alert">{error ? `${error}. Pick a device to try again.` : notice}</p>
    {/if}

    <section aria-labelledby="from">
      <h2 id="from">From</h2>
      <ul>
        {#each sources.displays as d (d.index)}
          {@render row("display", `Display ${d.index + 1}`, px(d.width, d.height), { kind: "display", index: d.index })}
        {/each}
        <li>
          <button class="row" aria-expanded={showApps} aria-pressed={src.kind === "window"} onclick={() => { showApps = !showApps; if (showApps) loadSources(); }}>
            <Icon name="app" /><span class="name">Application</span>
            <small>{src.kind === "window" ? (app?.exe || app?.title || "Closed") : ""}</small>
            <span class={["chev", { open: showApps }]}><Icon name="chevron" /></span>
          </button>
          {#if showApps}
            <ul class="apps">
              {#each sources.windows as w (w.id)}
                <li>
                  <button class="row" aria-pressed={same({ kind: "window", id: w.id }, src)} disabled={w.minimized || switching}
                    title={w.minimized ? "Minimised. Restore the window to share it." : w.title} onclick={() => pick({ kind: "window", id: w.id })}>
                    <span class="name">{w.title}</span><small>{w.minimized ? "Minimised" : w.exe}</small>
                  </button>
                </li>
              {:else}
                <li class="empty">No open windows to share.</li>
              {/each}
            </ul>
          {/if}
        </li>
        {@render row("audio", "Audio only", "", { kind: "audio" })}
        {@render planned("extend", "Extend desktop", "Needs a virtual display driver")}
        {@render planned("media", "Media…", "Playing files is not supported yet")}
      </ul>
    </section>

    <section aria-labelledby="to">
      <div class="head">
        <h2 id="to">To</h2>
        <button class={["icon-btn", { spin: scanning }]} aria-label="Refresh devices" title="Refresh devices" disabled={scanning} onclick={scan}><Icon name="refresh" /></button>
      </div>
      <ul>
        {#each receivers as r (r.id)}
          <li>
            <button class="row" aria-pressed={connected(r)} disabled={busy} title={r.model} onclick={() => start(r)}>
              <Icon name="tv" /><span class="name">{r.name}</span><small>{connected(r) ? "Connected" : r.paired ? "Paired" : "Needs PIN"}</small>
            </button>
          </li>
        {:else}
          <li class="empty">{scanning ? "Looking for Apple TVs…" : "No Apple TV found. Check that it is on and on this network, then refresh."}</li>
        {/each}
      </ul>
    </section>

    <footer>
      <small>{streaming && info ? `${info.fps} fps, up to ${+(info.bitrate_kbps / 1000).toFixed(1)} Mbit/s` : "Lorikeet"}</small>
      <button class="icon-btn" aria-label="Settings" title="Settings" onclick={() => { notice = ""; showSettings = true; }}><Icon name="settings" /></button>
    </footer>
  {/if}
</main>

<style>
  main { display: flex; flex-direction: column; gap: var(--gap); padding: 14px 16px 10px; }
  h1 { font: 600 17px/1.25 "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  p, small { color: var(--dim); font-size: 12px; font-variant-numeric: tabular-nums; }

  /* The logo is the status light: its waves are dim when idle, travel outwards while
     connecting and are fully lit while the TV shows the picture. */
  header { display: flex; align-items: center; gap: 14px; }
  .glyph { position: relative; flex: none; width: 84px; height: 46px; }
  .glyph img { position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; }
  .screen { mask: linear-gradient(90deg, transparent 21.5%, #000 0 78.5%, transparent 0); }
  .waves { mask: linear-gradient(90deg, #000 21.5%, transparent 0 78.5%, #000 0); opacity: .3; transition: opacity .3s; }
  .live .waves { opacity: 1; }
  .wait .waves { opacity: 1; mask: radial-gradient(circle, transparent 12px, #000 0) 50% / 100% no-repeat; clip-path: inset(0); animation: out 1.2s steps(4, jump-none) infinite; }
  @keyframes out { from { clip-path: inset(0 22%); } to { clip-path: inset(0 0); } }
  .now { min-width: 0; flex: 1; }

  .transport { display: flex; align-items: center; gap: 4px; }
  .go { flex: 1; min-width: 0; height: 36px; margin-right: 6px; padding: 0 14px; border-radius: 10px; background: var(--accent); color: var(--on-accent); font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .go:hover:not(:disabled) { filter: brightness(1.08); }
  .go:disabled { background: var(--well); color: var(--dim); }
  .stop { background: var(--ink); color: var(--bg); }
  .tog[aria-pressed="true"] { color: var(--accent); background: var(--tint); }

  .volume { display: flex; align-items: center; gap: 8px; margin: -4px 0 0 -7px; }
  .volume.off { opacity: .5; }
  output { min-width: 40px; text-align: right; color: var(--dim); font-size: 12px; font-variant-numeric: tabular-nums; }
  input[type="range"] { appearance: none; flex: 1; min-width: 0; height: 20px; margin: 0; background: none; cursor: pointer; }
  input[type="range"]::-webkit-slider-runnable-track { height: 4px; border-radius: 2px; background: linear-gradient(90deg, var(--accent) var(--v), var(--line) 0); }
  input[type="range"]::-webkit-slider-thumb { appearance: none; width: 14px; height: 14px; margin-top: -5px; border-radius: 50%; background: var(--ink); }

  section { display: flex; flex-direction: column; gap: 2px; }
  .head { display: flex; align-items: center; justify-content: space-between; margin: -6px -7px -4px 0; }
  .spin :global(svg) { animation: turn 1s linear infinite; }
  @keyframes turn { to { rotate: 1turn; } }

  .row { position: relative; display: flex; align-items: center; gap: 10px; width: calc(100% + 16px); min-height: var(--row); margin: 0 -8px; padding: 4px 8px; border-radius: 9px; text-align: left; }
  .row:hover:not(:disabled) { background: var(--hover); }
  .row:disabled { color: var(--dim); }
  .row[aria-pressed="true"] { background: var(--tint); color: var(--ink); }
  .row[aria-pressed="true"] :global(svg:first-child) { color: var(--accent); }
  .row :global(svg) { flex: none; color: var(--dim); }
  .name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .row small { flex: none; max-width: 45%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chev { display: grid; transition: rotate .15s; }
  .chev.open { rotate: 90deg; }
  .apps { max-height: 190px; margin: 2px 0 6px 9px; padding: 0 8px 0 19px; border-left: 1px solid var(--line); overflow: auto; scrollbar-width: thin; }
  .empty { padding: 8px 0; color: var(--dim); }
  .err { color: var(--bad); font-size: 13px; }

  footer { display: flex; align-items: center; justify-content: space-between; margin: -4px -7px 0 0; }

  form { display: flex; flex-direction: column; gap: var(--gap); }
  .pin { width: 100%; padding: 12px 12px 12px calc(12px + .5em); font-size: 28px; letter-spacing: .5em; text-align: center; background: var(--well); border: 1px solid var(--dim); border-radius: 12px; font-variant-numeric: tabular-nums; }
  .actions { display: flex; justify-content: flex-end; gap: 8px; }
  .actions .go { flex: none; margin: 0; }
  .quiet { padding: 0 12px; border-radius: 10px; color: var(--dim); }
  .quiet:hover { background: var(--hover); color: var(--ink); }
</style>
