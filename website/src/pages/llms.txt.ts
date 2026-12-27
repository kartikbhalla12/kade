// A plain summary for AI assistants, see https://llmstxt.org.
import { version, REPOSITORY } from "../lib/releases";

export const GET = ({ site }: { site: URL }) => {
  const link = (path: string) => new URL(path, site).href;
  return new Response(`# Kade

> Kade is a free, open source code editor for macOS (Apple Silicon) and Windows, built around Claude Code and Git. It is a fork of Zed. The current version is ${version}.

It uses an existing Claude login, without an API key or a Zed account. It has side chats, search in all chats, a chat window, several Claude accounts (one for each project), staging of single lines, a commit graph, GitHub pull requests, Jira, project search with replace, and a Spotify player. It leaves out Zed's telemetry, collaboration, remote projects, Vim mode, debugger and notebooks. It is not related to the "Kade" extension for VS Code, and not affiliated with Zed Industries or Anthropic.

- [Home](${link("/")}): features, questions and downloads
- [Install](${link("/install")}): steps for macOS and Windows
- [Several Claude Code accounts](${link("/claude-code-accounts")}): one for each project
- [Kade and Zed](${link("/kade-vs-zed")}): what's different
- [Shortcuts](${link("/shortcuts")}): for macOS and Windows
- [Changelog](${link("/changelog")}): every version
- [Source code](${REPOSITORY})
`);
};
