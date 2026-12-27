import { REPOSITORY } from "../lib/releases";

// Shown on the home page, and given to search engines as structured data.
export const faq = [
  {
    question: "What does it cost?",
    answer: `Kade is free. You need a Claude account.`,
  },
  {
    question: "What else do I need?",
    answer: `<a href="https://code.claude.com/docs">Claude Code</a> for completions and side chats, and the <a href="https://cli.github.com">GitHub CLI</a> for pull requests. Jira needs an API token from Atlassian, and the full Spotify player needs Premium and your own Client ID. Kade shows the steps.`,
  },
  {
    question: "Can I keep Zed installed?",
    answer: `Yes. Kade has its own settings. On a Mac, the two share their extensions and language tools.`,
  },
  {
    question: "Does Kade track me?",
    answer: `No. Kade sends no usage data and no crash reports. What you send to Claude goes to Anthropic, as it does in Claude Code.`,
  },
  {
    question: "Can I create pull requests?",
    answer: `Kade opens the browser for new pull requests and Jira issues. You can also ask Claude to do it.`,
  },
  {
    question: "Does it update itself?",
    answer: `No. New versions appear in the <a href="/changelog">changelog</a>, and you install them over the old one.`,
  },
  {
    question: "Can I read the code?",
    answer: `Yes, it’s <a href="${REPOSITORY}">on GitHub</a>, mostly under the GPL like Zed.`,
  },
];
