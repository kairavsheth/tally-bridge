import { defineConfig } from "vite";
import preact from "@preact/preset-vite";

// Vite options tailored for Tauri development.
// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [preact()],

  // Prevent Vite from obscuring Rust errors.
  clearScreen: false,
  server: {
    // Tauri expects a fixed port; fail if it is taken.
    port: 1420,
    strictPort: true,
    watch: {
      // Don't watch the Rust workspace.
      ignored: ["**/src-tauri/**"],
    },
  },
});
