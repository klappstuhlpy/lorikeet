import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

export default defineConfig({
  plugins: [svelte()],
  build: { assetsInlineLimit: 0 }, // the CSP has no img-src data:, so no inlined images
  clearScreen: false,
  server: { port: 1420, strictPort: true },
});
