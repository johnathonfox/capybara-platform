/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

const CORE_API = "http://localhost:8080";
const GATEWAY = "http://localhost:8090";

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5173,
    proxy: {
      "/auth": CORE_API,
      "/orders": CORE_API,
      "/positions": CORE_API,
      "/strategies": CORE_API,
      "/ws": { target: GATEWAY, ws: true },
    },
  },
  test: {
    globals: true,
    environment: "jsdom",
    setupFiles: ["./src/setupTests.ts"],
    css: false,
  },
});
