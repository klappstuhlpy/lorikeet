<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onMount } from "svelte";
  import logo from "./logo_cyan.png";

  type Receiver = { id: string; name: string; model: string; paired: boolean };

  let state = $state("idle");
  let receivers = $state<Receiver[]>([]);
  let monitors = $state<string[]>([]);
  let current = $state<Receiver | null>(null); // the device being mirrored to
  let scanning = $state(false);
  let pin = $state("");
  let asks = $state(0); // PIN requests in this attempt; more than one means the first code expired

  const busy = $derived(state === "connecting" || state === "streaming");
  const error = $derived(state.startsWith("error:") ? state.slice(6) : "");

  async function scan() {
    scanning = true;
    try { receivers = await invoke<Receiver[]>("list_receivers"); } finally { scanning = false; }
  }

  async function start(r: Receiver, p?: string) {
    current = r;
    pin = "";
    try { await invoke("start_mirror", { id: r.id, pin: p ?? null }); } catch (e) { if (state === "idle") state = `error:${e}`; }
  }

  const stop = () => invoke("stop_mirror");
  const pickMonitor = (e: Event) => invoke("set_monitor", { index: Number((e.target as HTMLSelectElement).value) });

  onMount(() => {
    invoke<string>("current_state").then((s) => (state = s));
    invoke<string[]>("list_monitors").then((m) => (monitors = m));
    scan();
    const un = listen<string>("mirror-state", (e) => {
      state = e.payload;
      if (state === "needs-pin") asks++;
      else if (state !== "connecting") asks = 0;
      if (state === "idle" || state.startsWith("error:")) scan();
    });
    return () => { un.then((f) => f()); };
  });
</script>

<main>
  <header>
    <img class="logo" src={logo} alt="" width="20" height="20" />
    <span class="dot" class:live={state === "streaming"} class:wait={state === "connecting"}></span>
    <h1>
      {#if state === "streaming"}Mirroring to {current?.name}
      {:else if state === "connecting"}Connecting to {current?.name}…
      {:else if state === "needs-pin"}Enter the code on {current?.name}
      {:else}Lorikeet{/if}
    </h1>
    {#if busy}<button class="stop" onclick={stop}>Stop</button>{/if}
  </header>

  {#if state === "needs-pin"}
    <form onsubmit={(e) => { e.preventDefault(); current && start(current, pin); }}>
      <p class="hint">{asks > 1 ? "Apple TV asked again. Enter the new code now shown on the TV." : "Type the 4-digit PIN shown on the TV."}</p>
      <!-- svelte-ignore a11y_autofocus -->
      <input bind:value={pin} oninput={() => (pin = pin.replace(/\D/g, ""))} inputmode="numeric" maxlength="4" placeholder="0000" aria-label="PIN" autofocus />
      <div class="row">
        <button type="button" class="quiet" onclick={stop}>Cancel</button>
        <button class="go" disabled={pin.length !== 4}>Pair</button>
      </div>
    </form>
  {:else}
    {#if error}<p class="err" role="alert">{error}. Pick the device to try again.</p>{/if}
    <ul>
      {#each receivers as r (r.id)}
        <li>
          <button disabled={busy} onclick={() => start(r)}>
            <span>{r.name}</span>
            <small>{r.paired ? r.model : `${r.model}, needs PIN`}</small>
          </button>
        </li>
      {:else}
        <li class="empty">{scanning ? "Looking for Apple TVs…" : "No Apple TV found on this network."}</li>
      {/each}
    </ul>
    <footer>
      <button class="quiet" onclick={scan} disabled={scanning}>Refresh</button>
      {#if monitors.length > 1}
        <select onchange={pickMonitor} disabled={busy} aria-label="Screen to mirror">
          {#each monitors as m, i}<option value={i}>{m}</option>{/each}
        </select>
      {/if}
    </footer>
  {/if}
</main>

<style>
  main { display: flex; flex-direction: column; height: 100vh; padding: 14px; gap: 10px; }
  header { display: flex; align-items: center; gap: 10px; min-height: 32px; }
  h1 { flex: 1; margin: 0; font-size: 15px; font-weight: 600; }
  .logo { border-radius: 4px; }
  .dot { width: 10px; height: 10px; border-radius: 50%; background: var(--dim); }
  .dot.wait { background: var(--blue); opacity: .6; }
  .dot.live { background: var(--blue); box-shadow: 0 0 0 0 var(--blue); animation: pulse 2s ease-out infinite; }
  @keyframes pulse { to { box-shadow: 0 0 0 9px transparent; } }
  @media (prefers-reduced-motion: reduce) { .dot.live { animation: none; } }
  ul { list-style: none; margin: 0; padding: 0; flex: 1; overflow: auto; display: flex; flex-direction: column; gap: 6px; }
  li button { width: 100%; display: flex; flex-direction: column; align-items: flex-start; padding: 10px 12px; text-align: left;
    background: var(--panel); border: 1px solid var(--line); border-radius: 8px; cursor: pointer; }
  li button:hover:not(:disabled) { border-color: var(--blue); }
  li button:disabled { opacity: .5; cursor: default; }
  small { color: var(--dim); }
  .empty { color: var(--dim); padding: 10px 2px; }
  .err { margin: 0; color: var(--bad); }
  .hint { margin: 0 0 10px; color: var(--dim); }
  form { flex: 1; display: flex; flex-direction: column; }
  input { width: 100%; padding: 12px; font-size: 28px; letter-spacing: .5em; text-align: center; background: var(--panel); border: 1px solid var(--line); border-radius: 8px; }
  .row { display: flex; justify-content: flex-end; gap: 8px; margin-top: 12px; }
  .go, .stop { background: var(--blue); color: #fff; border: 0; border-radius: 6px; padding: 6px 14px; cursor: pointer; }
  .go:disabled { opacity: .4; }
  .quiet { background: none; border: 0; color: var(--dim); cursor: pointer; padding: 6px 4px; }
  footer { display: flex; justify-content: space-between; align-items: center; }
  select { background: var(--panel); border: 1px solid var(--line); border-radius: 6px; padding: 4px 6px; }
</style>
