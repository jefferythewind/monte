import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The console and the LiveViewer backend share one origin: the API paths are
// forwarded to the backend, so the browser never needs CORS or credentials.
const backend = process.env.WHITEROSE_BACKEND || "http://127.0.0.1:8787";
const port = Number(process.env.WHITEROSE_PORT || 8790);
const API_PATHS = ["/events", "/state.json", "/strategy-log", "/strategy-history", "/strategy-control", "/healthz"];
const proxy = Object.fromEntries(API_PATHS.map(path => [path, { target: backend, changeOrigin: true }]));

export default defineConfig({
  plugins: [react()],
  define: {
    __WHITEROSE__: JSON.stringify({
      controlsEnabled: process.env.WHITEROSE_CONTROLS === "1",
      backendLabel: new URL(backend).host,
      backendUrl: process.env.WHITEROSE_BACKEND_URL || "",
    }),
  },
  server: { host: "127.0.0.1", port, strictPort: true, proxy },
  preview: { host: "127.0.0.1", port, strictPort: true, proxy },
});
