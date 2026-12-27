import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// The build is embedded into the `nightcap` binary (crates/app/tauri.conf.json).
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
});
