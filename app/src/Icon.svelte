<script module lang="ts">
  // 20x20 stroke paths.
  const paths = {
    display: "M3 4.5h14v9H3zM7.5 16.5h5M10 13.5v3",
    extend: "M2.5 5h9v7h-9zM11.5 8h6v7h-9v-3",
    app: "M3 4h14v12H3zM3 7.5h14M5.5 5.8h.01M7.5 5.8h.01",
    audio: "M8 14.5V4.5l8-1.5v10M8 14.5a2 2 0 1 1-4 0 2 2 0 0 1 4 0zM16 13a2 2 0 1 1-4 0 2 2 0 0 1 4 0z",
    media: "M4 3.5h12v13H4zM8.5 7.5v5l4-2.5z",
    pause: "M7 4.5v11M13 4.5v11",
    play: "M6.5 4v12l9.5-6z",
    cursor: "M5 3l10.5 7-4.8 1L8 15.5z",
    speaker: "M3 8v4h3l4 3.5v-11L6 8zM13 7.5a3.5 3.5 0 0 1 0 5M15.2 5a7 7 0 0 1 0 10",
    muted: "M3 8v4h3l4 3.5v-11L6 8zM13.5 8l4 4M17.5 8l-4 4",
    refresh: "M16 10a6 6 0 1 1-1.8-4.3M16.3 3v3.4h-3.4",
    settings: "M10 7.8a2.2 2.2 0 1 0 0 4.4 2.2 2.2 0 0 0 0-4.4zM10 4.7a5.3 5.3 0 1 0 0 10.6 5.3 5.3 0 0 0 0-10.6zM10 2.4v2.3M10 15.3v2.3M2.4 10h2.3M15.3 10h2.3M4.6 4.6l1.7 1.7M13.7 13.7l1.7 1.7M4.6 15.4l1.7-1.7M13.7 6.3l1.7-1.7",
    back: "M12 4.5L6.5 10l5.5 5.5",
    chevron: "M7.5 5l5 5-5 5",
    tv: "M2.5 4.5h15v9h-15zM6 16.5h8",
    check: "M4.5 10.5l3.5 3.5 7.5-8",
    phone: "M6 2.5h8v15H6zM9 15h2",
  };
  export type IconName = keyof typeof paths;
</script>

<script lang="ts">
  let { name }: { name: IconName } = $props();
</script>

<svg viewBox="0 0 20 20" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
  <path d={paths[name]} />
</svg>
