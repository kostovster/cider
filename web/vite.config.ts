import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwind from "@tailwindcss/vite";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BACKEND = "http://127.0.0.1:8080";
const PROXY_PATHS = ["/api", "/ws", "/health", "/ready"];

export default defineConfig({
  plugins: [react(), tailwind()],
  resolve: {
    alias: {
      "@": path.resolve(HERE, "src"),
    },
  },
  server: {
    port: 5173,
    proxy: Object.fromEntries(
      PROXY_PATHS.map((p) => [p, { target: BACKEND, changeOrigin: true, ws: p === "/ws" }]),
    ),
  },
  build: {
    outDir: "dist",
    sourcemap: true,
  },
});
