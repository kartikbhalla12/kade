# Kade website

The site at https://kade.kartikbhalla.dev, built with [Astro](https://astro.build). In this folder:

- `npm install`, then `npm run dev` to work on it
- `npm run build` writes the finished site to `dist`

## When it updates

- **A commit to `main`:** Vercel builds and publishes it. Other branches are off, see `vercel.json`.
- **A release:** `.github/workflows/deploy_website.yml` asks Vercel for a new build. The version, downloads and changelog are read from Kade's GitHub releases. The Windows button appears once a release has an `.exe`.

`npm run update-releases` refreshes `src/data/releases.json`, which is only used if GitHub can't be reached during a build.

## Setting it up on Vercel

1. Import the repository as a new project, with `website` as the **Root Directory** and `main` as the production branch. Keep "Include files outside the root directory" on.
2. Add the domain `kade.kartikbhalla.dev`, and the DNS record that Vercel shows.
3. Under **Settings → Git → Deploy Hooks**, create a hook for `main`. Save its address as the repository secret `VERCEL_DEPLOY_HOOK` on GitHub.

## Content

- Shortcuts: `docs/kade/shortcuts.md` and `shortcuts.pdf`
- Screenshots: `src/assets`, lossless WebP with two pixels for each one shown. `-phone` files are the crops for phones
