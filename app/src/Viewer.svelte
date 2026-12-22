<script lang="ts">
  import { Channel, invoke } from "@tauri-apps/api/core";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { onMount } from "svelte";
  import { locale, t } from "./i18n";
  import type { Settings } from "./types";

  // First byte of each message (receive.rs).
  const CONFIG = 0, KEY = 2, RESET = 3;

  let canvas: HTMLCanvasElement;
  let failed = $state(false);

  async function fullscreen() {
    const w = getCurrentWindow();
    await w.setFullscreen(!(await w.isFullscreen()));
  }

  onMount(() => {
    invoke<Settings>("get_settings").then((s) => locale.set(s.language));
    const ctx = canvas.getContext("2d")!;
    let decoder: VideoDecoder | null = null;
    let config: VideoDecoderConfig | null = null;
    let waitKey = true;
    let time = 0;

    function reset() {
      if (decoder && decoder.state !== "closed") decoder.close();
      decoder = null;
      waitKey = true;
    }

    function open() {
      reset();
      if (!config) return;
      decoder = new VideoDecoder({
        output: (frame) => {
          if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
            canvas.width = frame.displayWidth;
            canvas.height = frame.displayHeight;
          }
          ctx.drawImage(frame, 0, 0);
          frame.close();
          failed = false;
        },
        error: () => { failed = true; reset(); },
      });
      decoder.configure(config);
    }

    const video = new Channel<ArrayBuffer>((message) => {
      const bytes = new Uint8Array(message);
      const tag = bytes[0];
      const data = bytes.subarray(1);
      if (tag === CONFIG) {
        // avcC: version, profile, compatibility, level.
        const codec = "avc1." + [...data.subarray(1, 4)].map((b) => b.toString(16).padStart(2, "0")).join("");
        config = { codec, description: data.slice(), optimizeForLatency: true };
        open();
      } else if (tag === RESET) {
        config = null;
        failed = false;
        reset();
        ctx.clearRect(0, 0, canvas.width, canvas.height);
      } else {
        if (!decoder && tag === KEY) open();
        if (!decoder || (waitKey && tag !== KEY)) return;
        waitKey = false;
        decoder.decode(new EncodedVideoChunk({ type: tag === KEY ? "key" : "delta", timestamp: (time += 1000), data }));
      }
    });
    invoke("watch_receiver", { video });

    const keys = (e: KeyboardEvent) => {
      if (e.key === "f" || e.key === "F11") fullscreen();
      if (e.key === "Escape") getCurrentWindow().setFullscreen(false);
    };
    window.addEventListener("keydown", keys);
    return () => { window.removeEventListener("keydown", keys); reset(); };
  });
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div ondblclick={fullscreen}>
  <canvas bind:this={canvas}></canvas>
  {#if failed}<p role="alert">{$t("error.decode_failed")}</p>{/if}
</div>

<style>
  div { position: fixed; inset: 0; background: #000; }
  canvas { width: 100%; height: 100%; object-fit: contain; }
  p { position: absolute; inset: auto 0 16px; text-align: center; color: #fff; font-size: 14px; }
</style>
