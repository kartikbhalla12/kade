// Structured data, which tells search engines what Kade is. See https://schema.org.
import hero from "../assets/hero.webp";
import { mac, windows, version, releases, REPOSITORY } from "./releases";

const SITE = import.meta.env.SITE;
const link = (path: string) => new URL(path, SITE).href;
const author = { "@type": "Person", name: "Kartik Bhalla", url: "https://kartikbhalla.dev" };

export const software = {
  "@type": "SoftwareApplication",
  "@id": link("/#kade"),
  name: "Kade",
  alternateName: "Kade code editor",
  description: "A free, open source code editor built around Claude Code and Git. A fork of Zed.",
  url: link("/"),
  image: link("/og.png"),
  screenshot: link(hero.src),
  applicationCategory: "DeveloperApplication",
  applicationSubCategory: "Code editor",
  operatingSystem: windows ? "macOS 12 or later, Windows 10, Windows 11" : "macOS 12 or later",
  softwareVersion: version,
  datePublished: releases.at(-1)?.published_at,
  dateModified: releases[0].published_at,
  downloadUrl: [mac?.url, windows?.url].filter(Boolean),
  releaseNotes: link("/changelog"),
  license: "https://www.gnu.org/licenses/gpl-3.0.html",
  isAccessibleForFree: true,
  offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
  sameAs: [REPOSITORY],
  author,
};

export const website = {
  "@type": "WebSite",
  "@id": link("/#website"),
  name: "Kade",
  alternateName: ["Kade code editor", "Kade editor"],
  url: link("/"),
};

export const faqPage = (faq: { question: string; answer: string }[]) => ({
  "@type": "FAQPage",
  mainEntity: faq.map(({ question, answer }) => ({
    "@type": "Question",
    name: question,
    acceptedAnswer: { "@type": "Answer", text: answer.replace(/href="\//g, `href="${link("/")}`) },
  })),
});

export const breadcrumbs = (name: string, path: string) => ({
  "@type": "BreadcrumbList",
  itemListElement: [
    { "@type": "ListItem", position: 1, name: "Kade", item: link("/") },
    { "@type": "ListItem", position: 2, name, item: link(path) },
  ],
});

export const article = (headline: string, description: string, path: string) => ({
  "@type": "TechArticle",
  headline,
  description,
  url: link(path),
  image: link("/og.png"),
  about: { "@id": link("/#kade") },
  author,
});
