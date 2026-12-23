> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

<p align="center">
  <img src="./docs/kade/logo.svg" width="128" alt="Kade logo">
</p>

<h1 align="center">Kade</h1>

<p align="center">A fast, Claude-first code editor for macOS, built on <a href="https://github.com/zed-industries/zed">Zed</a>.</p>

![Kade with a file open next to a Claude chat](./docs/kade/screenshot-chat.png)

Kade is a personal fork of Zed. It keeps Zed's speed, makes Git work the way it does in VS Code, and puts Claude Code at the center. It uses your existing Claude login, so there is no API key and no Zed account.

## What's different

### Claude

- **Chats:** finished work folds into one line, edits show as cards, and any message can be copied, edited or forked into a new chat.
- **Sub-agents:** each one has its own row, and its work opens beside the chat.
- **Chat list:** each project shows its newest chats, including those started in the terminal.
- **Accounts:** choose a Claude account for each project, and see how much of its limit is left in the status bar.
- **Completions and commit messages** come from Claude too.

![A sub-agent's work next to the main chat](./docs/kade/screenshot-subagent.png)

### Git

- Staged and unstaged changes in separate groups, down to single lines.
- A commit graph, a commits view and file history inside the Git panel.
- The history of a file or of the selected lines, one revision at a time.
- Checkout, branch, cherry-pick, revert and reset from any commit.

![The Git panel with staged changes and the commit graph](./docs/kade/screenshot-git.png)

### Everything else

- PDFs, videos and phone photos open in a tab.
- The Kade Mocha Dark theme and a flat layout.
- Telemetry, collaboration, remote projects, Vim mode, the debugger UI and notebooks are removed.

## Shortcuts

Kade can use VS Code's shortcuts, plus a few of its own for chats, projects and Git. See [all shortcuts and how to set them up](./docs/kade/shortcuts.md), or print the [one-page PDF](./docs/kade/shortcuts.pdf).

[![Kade shortcuts cheat sheet](./docs/kade/shortcuts.png)](./docs/kade/shortcuts.pdf)

## Build it

There are no downloads, so you build Kade yourself. It is only used and tested on macOS.

1. Install [Claude Code](https://code.claude.com/docs) and sign in.
2. Install the [macOS build requirements](./docs/src/development/macos.md).
3. Run `cargo run --release`.

Kade keeps its settings in `~/.config/zed-fork`, separate from Zed's. To add a Claude account, add an entry like this to `settings.json`:

```json
{
  "agent_servers": {
    "Claude Work": {
      "type": "custom",
      "command": "npx",
      "args": ["-y", "@agentclientprotocol/claude-agent-acp@latest"],
      "env": { "CLAUDE_CONFIG_DIR": "/Users/you/.claude" }
    }
  }
}
```

## Credits and license

Kade is built on [Zed](https://zed.dev) by Zed Industries and its contributors. It is not affiliated with or endorsed by Zed Industries or Anthropic.

Like Zed, the source code is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked.
