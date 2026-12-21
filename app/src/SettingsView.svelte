<script lang="ts">
  import Icon from "./Icon.svelte";
  import type { Settings } from "./types";

  let { settings, save, back }: { settings: Settings; save: (p: Partial<Settings>) => void; back: () => void } = $props();

  const accents = ["cyan", "green", "violet", "coral", "amber"] as const;

  function saveBitrate(e: Event) {
    const v = Math.round(Number((e.currentTarget as HTMLInputElement).value));
    if (v > 0) save({ bitrate_kbps: Math.min(50000, Math.max(1000, v)) });
  }
</script>

{#snippet choice(label: string, key: keyof Settings, options: [unknown, string][])}
  <fieldset>
    <legend>{label}</legend>
    <div class="seg">
      {#each options as [value, text]}
        <label>
          <input type="radio" name={key} checked={settings[key] === value} onchange={() => save({ [key]: value })} />
          <span>{text}</span>
        </label>
      {/each}
    </div>
  </fieldset>
{/snippet}

{#snippet toggle(label: string, key: keyof Settings)}
  <label class="switch">
    <span>{label}</span>
    <input type="checkbox" role="switch" checked={!!settings[key]} onchange={(e) => { const on = e.currentTarget.checked; e.currentTarget.checked = !!settings[key]; save({ [key]: on }); }} />
  </label>
{/snippet}

<header>
  <!-- svelte-ignore a11y_autofocus -->
  <button class="icon-btn" onclick={back} aria-label="Back" autofocus><Icon name="back" /></button>
  <h1>Settings</h1>
</header>

<section aria-labelledby="s-picture">
  <h2 id="s-picture">Picture</h2>
  <p>Changes apply the next time you start.</p>
  {@render choice("Quality", "quality", [["low", "720p"], ["balanced", "1080p"], ["high", "1080p high"]])}
  {@render choice("Frames per second", "fps", [[30, "30"], [60, "60"]])}
  <fieldset>
    <legend>Bitrate</legend>
    <div class="seg">
      <label><input type="radio" name="rate" checked={settings.bitrate_kbps === null} onchange={() => save({ bitrate_kbps: null })} /><span>Auto</span></label>
      <label><input type="radio" name="rate" checked={settings.bitrate_kbps !== null} onchange={() => save({ bitrate_kbps: 8000 })} /><span>Manual</span></label>
    </div>
  </fieldset>
  {#if settings.bitrate_kbps !== null}
    <label class="switch">
      <span>Bitrate in kbit/s</span>
      <input class="num" type="number" min="1000" max="50000" step="500" value={settings.bitrate_kbps} onchange={saveBitrate} />
    </label>
  {/if}
</section>

<section aria-labelledby="s-sharing">
  <h2 id="s-sharing">Sharing</h2>
  {@render toggle("Share audio", "share_audio")}
  {@render toggle("Show mouse pointer", "show_cursor")}
  {@render toggle("Remember last source and device", "remember")}
</section>

<section aria-labelledby="s-look">
  <h2 id="s-look">Appearance</h2>
  {@render choice("Theme", "theme", [["system", "System"], ["light", "Light"], ["dark", "Dark"]])}
  {@render toggle("Animations", "animations")}
  {@render choice("Spacing", "density", [["comfortable", "Comfortable"], ["compact", "Compact"]])}
  <fieldset>
    <legend>Accent colour</legend>
    <div class="swatches">
      {#each accents as a}
        <input type="radio" name="accent" class={a} aria-label={a} title={a} checked={settings.accent === a} onchange={() => save({ accent: a })} />
      {/each}
    </div>
  </fieldset>
</section>

<section aria-labelledby="s-app">
  <h2 id="s-app">App</h2>
  {@render toggle("Hide when I click elsewhere", "auto_hide")}
  {@render toggle("Start with Windows", "autostart")}
</section>

<style>
  header { display: flex; align-items: center; gap: 6px; margin-left: -8px; }
  h1 { font: 600 17px/1.2 "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif; }
  section { display: flex; flex-direction: column; gap: 2px; }
  section + section { border-top: 1px solid var(--line); padding-top: var(--gap); }
  p { color: var(--dim); font-size: 12px; }
  fieldset, .switch { display: flex; align-items: center; justify-content: space-between; gap: 12px; min-height: var(--row); margin: 0; padding: 0; border: 0; }
  legend { float: left; padding: 0; }
  .switch { cursor: pointer; }

  .seg { display: flex; padding: 2px; border-radius: 9px; background: var(--well); }
  .seg label { position: relative; cursor: pointer; }
  .seg input { position: absolute; inset: 0; margin: 0; opacity: 0; cursor: pointer; }
  .seg span { display: block; padding: 3px 9px; border-radius: 7px; color: var(--dim); font-size: 12px; transition: background-color .15s; }
  .seg input:checked + span { background: var(--accent); color: var(--on-accent); font-weight: 600; }
  .seg input:focus-visible + span { outline: 2px solid var(--accent); outline-offset: 2px; }

  [role="switch"] { appearance: none; position: relative; flex: none; width: 36px; height: 20px; margin: 0; border-radius: 10px; background: var(--well); border: 1px solid var(--dim); cursor: pointer; transition: background-color .15s; }
  [role="switch"]::before { content: ""; position: absolute; top: 3px; left: 3px; width: 12px; height: 12px; border-radius: 50%; background: var(--dim); transition: translate .22s var(--spring), width .12s, background-color .15s; }
  [role="switch"]:checked { background: var(--accent); border-color: var(--accent); }
  [role="switch"]:checked::before { translate: 16px; background: var(--on-accent); }
  [role="switch"]:active::before { width: 16px; }
  [role="switch"]:checked:active::before { translate: 12px; }

  .num { width: 88px; padding: 4px 8px; border-radius: 8px; border: 1px solid var(--dim); background: var(--well); text-align: right; font-variant-numeric: tabular-nums; }

  .swatches { display: flex; gap: 8px; }
  .swatches input { appearance: none; transition: box-shadow .18s var(--spring), scale .14s var(--spring); width: 22px; height: 22px; margin: 0; border-radius: 50%; background: var(--c); cursor: pointer; }
  .swatches input:hover { scale: 1.15; }
  .swatches input:checked { box-shadow: 0 0 0 2px var(--bg), 0 0 0 4px var(--ink); }
  .swatches input:focus-visible { outline-offset: 5px; }
  .cyan { --c: light-dark(#006f88, #22ccf2); }
  .green { --c: light-dark(#1c7340, #5cd98d); }
  .violet { --c: light-dark(#6547c0, #b6a1ff); }
  .coral { --c: light-dark(#b23a2a, #ff937f); }
  .amber { --c: light-dark(#855600, #f6bd4b); }
</style>
