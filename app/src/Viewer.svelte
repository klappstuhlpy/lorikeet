<script lang="ts">
  import { Channel, invoke } from "@tauri-apps/api/core";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { onMount } from "svelte";
  import { locale, t } from "./i18n";
  import type { Settings } from "./types";

  // First byte of each message (receive.rs).
  const CONFIG = 0, KEY = 2, RESET = 3, AUDIO = 4, VOLUME = 5;
  // Seconds of sound held back against network jitter, and the most before some is skipped.
  const CUSHION = 0.08, MAX_LAG = 0.3;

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

    const sound = new AudioContext({ sampleRate: 44100 });
    const volume = sound.createGain();
    volume.connect(sound.destination);
    let playAt = 0;

    function play(data: Uint8Array) {
      const pcm = new DataView(data.buffer, data.byteOffset, data.byteLength);
      const frames = data.byteLength / 8;
      if (playAt < sound.currentTime) playAt = sound.currentTime + CUSHION;
      if (!frames || playAt > sound.currentTime + MAX_LAG) return;
      const buffer = sound.createBuffer(2, frames, 44100);
      for (let channel = 0; channel < 2; channel++) {
        const out = buffer.getChannelData(channel);
        for (let i = 0; i < frames; i++) out[i] = pcm.getFloat32((i * 2 + channel) * 4, true);
      }
      const source = sound.createBufferSource();
      source.buffer = buffer;
      source.connect(volume);
      source.start(playAt);
      playAt += buffer.duration;
    }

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
      if (tag === AUDIO) {
        play(data);
      } else if (tag === VOLUME) {
        volume.gain.value = new DataView(message).getFloat32(1, true);
      } else if (tag === CONFIG) {
        // avcC: version, profile, compatibility, level.
        const codec = "avc1." + [...data.subarray(1, 4)].map((b) => b.toString(16).padStart(2, "0")).join("");
        config = { codec, description: data.slice(), optimizeForLatency: true };
        open();
      } else if (tag === RESET) {
        config = null;
        failed = false;
        volume.gain.value = 1;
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
    return () => { window.removeEventListener("keydown", keys); reset(); sound.close(); };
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
