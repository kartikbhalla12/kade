import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://kade.kartikbhalla.dev",
  trailingSlash: "never",
  // One request less before the first paint: the styles are small enough to go into each page.
  build: { format: "file", inlineStylesheets: "always" },
  // The shortcuts come from ../docs/kade.
  vite: { server: { fs: { allow: [".."] } } },
});
