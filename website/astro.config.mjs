import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://kade.kartikbhalla.dev",
  trailingSlash: "never",
  build: { format: "file" },
  // The shortcuts come from ../docs/kade.
  vite: { server: { fs: { allow: [".."] } } },
});
