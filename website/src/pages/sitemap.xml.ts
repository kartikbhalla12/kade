import { releases } from "../lib/releases";

// Only these pages change with a release, so only they have a date.
const released = releases[0].published_at.slice(0, 10);
const pages: [path: string, changed?: string][] = [
  ["/", released],
  ["/install", released],
  ["/changelog", released],
  ["/shortcuts"],
  ["/claude-code-accounts"],
  ["/kade-vs-zed"],
];

export const GET = ({ site }: { site: URL }) => {
  const urls = pages.map(([path, changed]) => `<url><loc>${new URL(path, site)}</loc>${changed ? `<lastmod>${changed}</lastmod>` : ""}</url>`);
  return new Response(
    `<?xml version="1.0" encoding="UTF-8"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">${urls.join("")}</urlset>`,
    { headers: { "Content-Type": "application/xml" } },
  );
};
