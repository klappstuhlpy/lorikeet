<script lang="ts">
  import { NAMES, t } from "./i18n";
  import Icon from "./Icon.svelte";
  import type { Settings } from "./types";

  let { settings, save, back, removeDriver }: { settings: Settings; save: (p: Partial<Settings>) => void; back: () => void; removeDriver?: () => void } = $props();

  const accents = ["cyan", "green", "violet", "coral", "amber"] as const;

  function saveBitrate(e: Event) {
    const v = Math.round(Number((e.currentTarget as HTMLInputElement).value));
    if (v > 0) save({ bitrate_kbps: Math.min(50000, Math.max(1000, v)) });
  }
</script>

{#snippet choice(label: string, key: keyof Settings, options: [unknown, string][])}
  <fieldset class="line">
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
  <label class="line switch">
    <span>{label}</span>
    <input type="checkbox" role="switch" checked={!!settings[key]} onchange={(e) => { const on = e.currentTarget.checked; e.currentTarget.checked = !!settings[key]; save({ [key]: on }); }} />
  </label>
{/snippet}

<header>
  <!-- svelte-ignore a11y_autofocus -->
  <button class="icon-btn" onclick={back} aria-label={$t("settings.back")} autofocus><Icon name="back" /></button>
  <h1>{$t("settings.title")}</h1>
</header>

<section aria-labelledby="s-picture">
  <h2 id="s-picture">{$t("settings.picture")}</h2>
  <div class="group">
    {@render choice($t("settings.quality"), "quality", [["low", "720p"], ["balanced", "1080p"], ["high", "1080p+"]])}
    {@render choice($t("settings.fps"), "fps", [[30, "30"], [60, "60"]])}
    <fieldset class="line">
      <legend>{$t("settings.bitrate")}</legend>
      <div class="seg">
        <label><input type="radio" name="rate" checked={settings.bitrate_kbps === null} onchange={() => save({ bitrate_kbps: null })} /><span>{$t("settings.auto")}</span></label>
        <label><input type="radio" name="rate" checked={settings.bitrate_kbps !== null} onchange={() => save({ bitrate_kbps: 8000 })} /><span>{$t("settings.manual")}</span></label>
      </div>
    </fieldset>
    {#if settings.bitrate_kbps !== null}
      <label class="line">
        <span>{$t("settings.bitrateKbps")}</span>
        <input class="num" type="number" min="1000" max="50000" step="500" value={settings.bitrate_kbps} onchange={saveBitrate} />
      </label>
    {/if}
  </div>
  <p>{$t("settings.pictureHint")}</p>
</section>

<section aria-labelledby="s-sharing">
  <h2 id="s-sharing">{$t("settings.sharing")}</h2>
  <div class="group">
    {@render choice($t("transport.audio"), "share_audio", [[true, $t("audio.tv")], [false, $t("audio.pc")]])}
    {@render toggle($t("transport.cursor"), "show_cursor")}
    {@render toggle($t("settings.remember"), "remember")}
  </div>
</section>

<section aria-labelledby="s-look">
  <h2 id="s-look">{$t("settings.look")}</h2>
  <div class="group">
    {@render choice($t("settings.language"), "language", [["system", $t("settings.themeSystem")], ...Object.entries(NAMES)])}
    {@render choice($t("settings.theme"), "theme", [["system", $t("settings.themeSystem")], ["light", $t("settings.themeLight")], ["dark", $t("settings.themeDark")]])}
    {@render choice($t("settings.density"), "density", [["comfortable", $t("settings.comfortable")], ["compact", $t("settings.compact")]])}
    <fieldset class="line">
      <legend>{$t("settings.accent")}</legend>
      <div class="swatches">
        {#each accents as a}
          <input type="radio" name="accent" class={a} aria-label={$t(`settings.accent.${a}`)} title={$t(`settings.accent.${a}`)} checked={settings.accent === a} onchange={() => save({ accent: a })} />
        {/each}
      </div>
    </fieldset>
    {@render toggle($t("settings.animations"), "animations")}
  </div>
</section>

<section aria-labelledby="s-app">
  <h2 id="s-app">{$t("settings.app")}</h2>
  <div class="group">
    {@render toggle($t("settings.autoHide"), "auto_hide")}
    {@render toggle($t("settings.autostart"), "autostart")}
  </div>
  {#if removeDriver}<button class="button" onclick={removeDriver}>{$t("settings.removeDriver")}</button>{/if}
</section>

<style>
  header { display: flex; align-items: center; gap: 6px; margin-left: -8px; }
  h1 { font: 600 16px/1.3 "Segoe UI Variable Display", "Segoe UI", system-ui, sans-serif; }
  section { display: flex; flex-direction: column; gap: 6px; }
  .group { background: var(--surface); border: 1px solid var(--line); border-radius: 8px; padding: 2px 12px; }
  .line { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: 4px 12px; min-height: var(--row); margin: 0; padding: 4px 0; border: 0; }
  .line + :global(.line) { border-top: 1px solid var(--line); }
  legend { float: left; padding: 0; }
  .switch { flex-wrap: nowrap; cursor: pointer; }

  .seg label { position: relative; cursor: pointer; }
  .seg input { position: absolute; inset: 0; margin: 0; opacity: 0; cursor: pointer; }
  .seg input:focus-visible + span { outline: 2px solid var(--accent); }

  .num { width: 88px; padding: 4px 8px; border-radius: 5px; border: 1px solid var(--line); background: var(--bg); text-align: right; font-variant-numeric: tabular-nums; }

  .swatches { display: flex; gap: 8px; }
  .swatches input { appearance: none; width: 20px; height: 20px; margin: 0; border-radius: 50%; background: var(--c); cursor: pointer; }
  .swatches input:checked { box-shadow: 0 0 0 2px var(--surface), 0 0 0 4px var(--ink); }
  .swatches input:focus-visible { outline-offset: 5px; }
  .cyan { --c: light-dark(#006f88, #22ccf2); }
  .green { --c: light-dark(#1c7340, #5cd98d); }
  .violet { --c: light-dark(#6547c0, #b6a1ff); }
  .coral { --c: light-dark(#b23a2a, #ff937f); }
  .amber { --c: light-dark(#855600, #f6bd4b); }
</style>
