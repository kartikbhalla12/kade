# Personal Zed fork: plan

A personal, Claude-first build of Zed. It is not meant to go back upstream, but it should stay
easy to merge from `zed-industries/zed` (remote `upstream`).

Update this file when a step finishes or a decision changes.

## Status

| Step | Status |
|---|---|
| 0. Baseline build | Done |
| 1. Strip unneeded features | Done, except the `agent` crate (deleted in step 4) |
| 2. Claude account per project, Claude completions, no Zed login | Done |
| Commit messages through Claude | Done, confirmed by the user |
| Claude usage in the status bar | Done, waiting for the user to try it |
| **3. Git editor: VS Code style plus GitLens features** | **Next: agree on the features first** |
| Inline assist with Claude | After step 3, plan it first |
| 4. Agent window rework | To do, discuss the design first |
| Claude Duet | Parked: no way to integrate it was found |

Branches build on each other: `personal/baseline` → `strip` → `claude-completion` →
`remove-zed-login` → `claude-only` (current). Nothing is pushed.

## Step 3: git editor

Goal: a git experience like VS Code's source control view, plus the GitLens features the user
relies on, written in Rust inside the existing crates.

Still open: which VS Code and GitLens features the user uses most, and what they dislike about the
current git panel. Suggested first slice: side-by-side diff with stage buttons, who changed this
line, and file history.

Much of this exists already, so compare before building. In `crates/git_ui/src`:

- `git_panel.rs`: the panel, staging, and the commit box with its Claude button
- `project_diff.rs`, `staged_diff.rs`, `unstaged_diff.rs`, `solo_diff_view.rs`, `branch_diff.rs`,
  `multi_diff_view.rs`: diff views; `diff_view_style` already defaults to `split`
- `blame_ui.rs`, `commit_tooltip.rs`: blame; `git.inline_blame` is already on
- `git_graph.rs`, `commit_view.rs`, `commit_context_menu.rs`: commit graph and commit details
- `conflict_view.rs`, `stash_picker.rs`, `branch_picker.rs`: conflicts, stashes, branches

How to work on it:

1. Try the current git features and list the gaps against VS Code and GitLens.
2. Agree on the list and its order with the user before writing code.
3. Build one feature at a time on a new branch, `personal/git-editor`, from `personal/claude-only`.

## Later steps

- **Inline assist:** select code, type an instruction, get the edit in place. Upstream removed this
  feature before the fork, so it is a new feature on the Claude connection.
- **Agent window:** the user finds the current agent and sub-agent flow very bad. Ask for the two
  or three biggest complaints and screenshots, then agree on a design. Delete the `agent` crate and
  its leftovers here (search for `shortcut:` comments, and the Skills settings page).

## Decisions

- Claude only. Completions and commit messages run the `claude` command with the account's login,
  never an API key. The code is in `crates/claude_completion`.
- Accounts are the `agent_servers` entries that set `CLAUDE_CONFIG_DIR` (Work and Personal). Each
  project asks which one to use.
- Completions use Sonnet, not Haiku. If that is too slow, discuss it.
- Usage numbers come from Claude Code's `get_usage` control request. It was found by testing, so a
  Claude Code update may break it.
- The editor is called **Kade**, with a K whose arms curve like git branches (source files in
  `../kade-logo`). Only the Dev channel is renamed, because the other channel names refer to the real
  Zed apps. The data folder, bundle identifier, crate names and `zed` command keep their names, so
  existing data still loads and upstream still merges. "Zed Agent", "Zed Pro" and the Zed keymap also
  keep theirs.
- Removed: Zed sign-in, collaboration, Vim mode, the debugger UI, notebooks, SSH/WSL/dev container
  projects, every other completion provider, and the Cursor agent.
- To stay mergeable, unplug a feature first, and delete only code that separates cleanly. The
  `remote` crates and the debugger core in `project` are kept because other code needs them.

## Working notes

- Run the fork with `./target/debug/zed`. Its settings are in `~/.config/zed-fork/`. Never put
  fork-only values in `~/.config/zed/`, which belongs to the daily Zed Preview.
- Both apps log to `~/Library/Logs/Zed/Zed.log`.
- To try a build without touching the running copy, pass `--user-data-dir <empty folder>`. That
  folder then also holds the settings, in `config/settings.json`.
- Load Rust with `. ~/.cargo/env`, and build with `CARGO_INCREMENTAL=0` because the disk is often
  nearly full (`target/` reaches 100 GB).
- Before each commit: tests of the crates that changed, `./script/clippy`, `cargo fmt --check`.
- `extensions_ui` test `test_suggestion_returns_after_failed_install` fails on this machine. The
  cause is probably local, but that is not confirmed.
- Use the `kartikbhalla12` GitHub account through `GH_TOKEN`, never `gh auth switch`. Push only
  when asked.
- Never remove the two review lines at the top of `README.md` (see `AGENTS.md`).
