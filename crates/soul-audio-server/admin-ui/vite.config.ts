import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// The admin UI is served under /admin by soul-audio-server, so every built asset URL
// and the client router share that base. The dev server proxies the API and
// OAuth routes to a locally running soul-audio-server (default bind 127.0.0.1:8080)
// so `npm run dev` gives HMR against the real backend.
const BACKEND = process.env.SOUL_SERVER_URL ?? "http://127.0.0.1:8080";
const proxy = Object.fromEntries(
  ["/admin/api", "/v0", "/authorize", "/token", "/revoke", "/jwks"].map((p) => [
    p,
    { target: BACKEND, changeOrigin: true },
  ]),
);

export default defineConfig({
  base: "/admin/",
  plugins: [react(), tailwindcss()],
  server: { proxy },
  test: {
    globals: true,
    environment: "jsdom",
    setupFiles: ["./src/test-setup.ts"],
    css: true,
  },
});
