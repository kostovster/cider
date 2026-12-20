import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
// Headroom over the 5 s default for a test whose waits run on a loaded host.
const TEST_TIMEOUT_MS = 15_000;
// The per-test limits measure wall time; workers beyond the CPU a run actually gets only split it.
const MAX_WORKERS = "25%";

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      "@": path.resolve(HERE, "src"),
    },
  },
  test: {
    environment: "jsdom",
    setupFiles: ["./src/test/setup.ts"],
    css: false,
    restoreMocks: true,
    testTimeout: TEST_TIMEOUT_MS,
    maxWorkers: MAX_WORKERS,
    unstubGlobals: true,
  },
});
