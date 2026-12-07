import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { fileURLToPath } from "node:url";

/**
 * Tauri adds a nonce to style-src for every <style> element in the bundled
 * HTML, and a nonce makes browsers ignore the CSP's 'unsafe-inline', which the
 * inline styles set at runtime (popup positions, charts) need. Keep the
 * desktop HTML free of them.
 */
function noInlineStyleElements(): Plugin {
  return {
    name: "pap:no-inline-style-elements",
    apply: "build",
    transformIndexHtml: {
      order: "post",
      handler(html) {
        if (/<style[\s>]/i.test(html)) throw new Error("index.html has a <style> element; Tauri would add a style-src nonce and disable 'unsafe-inline'");
      },
    },
  };
}

export default defineConfig(({ mode }) => {
  const web = mode === "web";
  return {
  root: "src/renderer",
  plugins: [react(), tailwindcss(), ...web ? [] : [noInlineStyleElements()]],
  resolve: { alias: {
    "@": fileURLToPath(new URL("./src/renderer", import.meta.url)),
    "#backend": fileURLToPath(new URL(web ? "./src/renderer/backends/http-api.ts" : "./src/renderer/backends/tauri-api.ts", import.meta.url)),
  } },
  build: {
    // The system webview runs the bundle: WebView2 (Chromium) on Windows and
    // WebKit elsewhere, as old as Safari 16.0 on the macOS 13.0 minimum.
    // Vite's default (Baseline Widely Available, Safari 16.4) lets newer
    // syntax such as RegExp lookbehind through, which Safari 16.0 cannot
    // parse; these are the targets of Tauri's Vite guide
    // (https://v2.tauri.app/start/frontend/vite/).
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari13",
    assetsInlineLimit: 0,
    // Both builds load from a local source (the app bundle, or the backend's
    // web UI listener), so the entry chunk is not split by route; the limit
    // leaves room for it and still flags an unexpected dependency.
    chunkSizeWarningLimit: 1_000,
    emptyOutDir: true,
    outDir: web ? "../../runtime/web-dist" : "../../dist",
  },
  clearScreen: false,
  server: {
    strictPort: true,
  },
  };
});
