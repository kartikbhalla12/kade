import saved from "../data/releases.json";

export const REPOSITORY = "https://github.com/kartikbhalla12/kade";

interface Asset { name: string; size: number; browser_download_url: string }
interface Release {
  tag_name: string; published_at: string; html_url: string; body: string;
  draft?: boolean; prerelease?: boolean; assets: Asset[];
}

async function load(): Promise<Release[]> {
  try {
    const response = await fetch(
      "https://api.github.com/repos/kartikbhalla12/kade/releases?per_page=100",
      { signal: AbortSignal.timeout(10_000) },
    );
    if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
    const releases = ((await response.json()) as Release[]).filter((r) => !r.draft && !r.prerelease);
    if (releases.length > 0) return releases;
  } catch (error) {
    console.warn("Using the saved releases:", error);
  }
  return saved;
}

export const releases = await load();

const latest = releases[0];
const download = (ending: string) => {
  const asset = latest.assets.find((asset) => asset.name.endsWith(ending));
  return asset && { url: asset.browser_download_url, size: `${Math.round(asset.size / 1e6)} MB` };
};

export const version = latest.tag_name.replace(/^v/, "");
export const mac = download(".dmg");
export const windows = download(".exe");
