// Saves Kade's public releases, which the site uses when GitHub can't be reached during a build.
import { writeFile } from "node:fs/promises";

const response = await fetch("https://api.github.com/repos/kartikbhalla12/kade/releases?per_page=100");
if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
const releases = (await response.json())
  .filter((release) => !release.draft && !release.prerelease)
  .map(({ tag_name, published_at, html_url, body, assets }) => ({
    tag_name, published_at, html_url, body,
    assets: assets.map(({ name, size, browser_download_url }) => ({ name, size, browser_download_url })),
  }));
await writeFile(new URL("../src/data/releases.json", import.meta.url), JSON.stringify(releases, null, 2) + "\n");
console.log(`Saved ${releases.length} releases, the newest is ${releases[0].tag_name}`);
