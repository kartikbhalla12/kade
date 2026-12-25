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
| **3. Git editor: VS Code style plus GitLens features** | **In progress, see the slices below** |
| Darker theme (Kade Mocha Dark) and the flat layout | Done, installed by the user |
| File History section, and the GitHub account in the status bar | Done, waiting for the user to try them |
| PDFs, videos and phone photos open in a tab | Done, waiting for the user to try it |
| Inline assist with Claude | After step 3, plan it first |
| **4. Agent window rework** | Built from the approved mockup, waiting for the user to try it |
| Chat in its own window | Built, waiting for the user to try it |
| Spotify in the status bar | Built, waiting for the user to try it |
| Kade for Windows | Planned, see "Windows". Nothing is fixed yet |
| Claude Duet | Parked: no way to integrate it was found |

Branches build on each other: `personal/baseline` → `strip` → `claude-completion` →
`remove-zed-login` → `claude-only` → `git-editor` (current). Nothing is pushed.

## Step 3: git editor

Goal: a git experience like VS Code's source control view, plus the GitLens features the user
relies on, written in Rust inside the existing crates.

The rule: keep Zed's look, but make it work like VS Code. The user finds VS Code's staged/unstaged
flow much better than Zed's, and relies on two views: Source Control's **Graph** and GitLens's
**Commits**. They do not use a 3-way merge editor.

| Slice | Status |
|---|---|
| 1. Staging like VS Code | Done, confirmed by the user |
| 2. Graph section inside the git panel | Done, confirmed by the user |
| 3. GitLens Commits view: commits that expand to their files | Done, confirmed by the user |
| 4. Commit & Push, and Sync | Done, confirmed by the user |
| 5. File history that opens only that file, with previous and next revision | Done, confirmed by the user |
| 6. Stage only the selected lines | Done, confirmed by the user |
| 7. History of a line or selection | Done, confirmed by the user |
| 8. Commit actions: checkout, branch from here, cherry-pick, revert, reset | Done, confirmed by the user |

Slice 1: "Staged Changes" and "Changes" groups by default, hover buttons (open, discard, stage or
unstage) instead of checkboxes, and one click opens that file's diff in a reused preview tab. Rows
show a file type icon on the left and a coloured status letter (U, M, A, D, R) on the right. File
names have no status colour, and are followed by their folder, small and grey. The
old behaviour is still there through `git_panel.status_style`, `git_panel.group_by` and `git_panel.entry_primary_click_action`.
A file with nothing in the diff base, such as a new file, opens in a single pane at any width, and
split diffs no longer flash the wrong layout while the pane is being measured (`split.rs`).

Slice 2, from the user's screenshot: a collapsible, resizable section at the bottom of the panel
(`git_graph/graph_section.rs`), one line per commit with its lanes, subject, author and first branch
chip. "Auto" shows the current branch, its upstream and the branch it was created from; "All" shows everything.
Its header has go to current commit, fetch, pull, push and open full graph. A click previews the
commit's changes and a double click keeps the tab. It reuses the full graph's lane code. Not done:
keyboard navigation. The base comes from `Repository::base_branch`: what GitLens or VS Code saved in
the git config, then the reflog, then the default branch.

Jira keys in commit messages open the issue (`issue_links.rs`), using the `git.jira_url` setting.
The user's address belongs in their own settings file, never in the repo.

Slice 3, from the user's screenshot: a "Commits" section below the graph, collapsed by default
(`git_graph/commits_section.rs`). It shows the upstream's state, "Compare with <base>", then the
branch's commits, each of which expands to a tree of its changed files. A file opens its diff in that
commit. Hover buttons: open changes, compare with the working tree, copy SHA, open on the remote.
A header button switches the files between a tree and a list.
Not done: expanding the comparison in place, and renamed files (they show as deleted plus added).

Slice 4: the commit button's menu has Commit & Push and Commit & Sync, and the button that was Push or
Pull is now Sync, which pulls and then pushes. Each step runs only if the one before it worked. They
are left out while amending, because syncing would merge the old version of the commit back in. Pull
follows each repository's own merge or rebase setting.

Slice 5: opening a commit from a file's history shows only that file. A single-file commit view has
previous and next revision buttons, which reuse the tab and follow renames, and a button that shows
the whole commit. The list comes from `Repository::file_revisions`.

Slice 6: Stage, Unstage and Discard Selected Lines, in the editor's context menu and on `cmd-k
cmd-alt-s`, `cmd-k cmd-n` and `cmd-k cmd-r`, as in VS Code. The text logic is in
`buffer_diff/src/line_selection.rs`. Selecting one side of a changed line takes the other with it.

Slice 7: View History of Selected Lines, in the editor's context menu. It opens the file history view
with only the commits that changed those lines (`LogSource::Lines`, `git log -L`). Opening one shows
the file with those lines selected, and previous and next step through the lines' own history. The
line numbers are tied to the commit the history was opened at.

Slice 8: the commit context menu (`commit_actions.rs`) has Checkout, Create Branch from Here,
Cherry-Pick, Revert, and Reset (keep or discard changes). Reset asks first and says what is lost. A
cherry-pick or revert that stops without a conflict is undone. A bar above the commit box continues
or cancels a merge, rebase, cherry-pick or revert that stopped at conflicts.

Much of this exists already, so compare before building. In `crates/git_ui/src`:

- `git_panel.rs`: the panel, staging, and the commit box with its Claude button
- `project_diff.rs`, `staged_diff.rs`, `unstaged_diff.rs`, `solo_diff_view.rs`, `branch_diff.rs`,
  `multi_diff_view.rs`: diff views; `diff_view_style` already defaults to `split`
- `blame_ui.rs`, `commit_tooltip.rs`: blame; `git.inline_blame` is already on
- `git_graph.rs`, `commit_view.rs`, `commit_context_menu.rs`: commit graph and commit details
- `conflict_view.rs`, `stash_picker.rs`, `branch_picker.rs`: conflicts, stashes, branches

Build one slice at a time and let the user try it before starting the next.

## Later steps

- **Global search:** built, waiting for the user to try it: a Search panel on the left (`crates/search/src/search_panel.rs`)
  that lists files first and replaces in them. Zed's search tab is removed (`project_search.rs`), with
  the outline panel's list of its results. When Zed changes that file, a merge says it was deleted
  here: keep it deleted.
- **Inline assist:** select code, type an instruction, get the edit in place. Upstream removed this
  feature before the fork, so it is a new feature on the Claude connection.
- **Agent window, what is left:** delete the `agent` crate and its leftovers here (search for `shortcut:`
  comments, and the Skills settings page). Search inside the text of past chats, which the adapter
  has no cheap way to do.

## Step 4: agent window

The model is the Claude desktop app. Kade is only a wrapper around Claude Code, reached through the
`claude-agent-acp` adapter. In `crates/agent_ui/src/conversation_view`:

- **Connection:** ACP v2 (`acp-beta` is always on), which editing and forking need. The adapter runs
  the user's own self-updating `claude` (`project/src/claude_executable.rs`), and `agent_update.rs`
  offers a new version without losing the chat.
- **Transcript** (`thread_view/`): runs of work fold into one line and show live while they run, edits
  are cards that open by themselves up to 12 lines, and messages are bubbles with Edit, Copy and Fork.
  Claude cannot replace the first message of a chat, so Edit opens that one in a new chat.
- **Context** (`context_chips.rs`): a code selection is sent once with the next message. The open file
  and terminal text are only suggestions, because terminals often show secrets.
- **Escape** (`stop_confirmation.rs`): only a second press within 3 seconds stops the agent.
- **Sub-agents** (`subagent_strip.rs`, `subagent_side_view.rs`): a row each above the message box, and
  their work opens beside the chat from 900 pixels wide, otherwise in its place.
- **Chats** (`sidebar/src/chat_list.rs`): includes chats that Kade did not start. They are listed from
  agents that are already connected, and get a record only once opened.

## Chat window

The chats can move to a window of their own, for a second monitor (`sidebar/src/chat_window.rs`,
`agent::ToggleChatWindow`). The code window keeps the projects and files. It is the same
`AgentPanel` in both cases, taken out of its dock.

**Check this after merging Zed.** It changes how Zed keeps panels and windows together, so an update
can break it without a conflict:

- `workspace.rs`: `detach_panel` and `attach_panel`, and `window_to_use_instead_of`, which sends
  files, modals and items to the code window when the chat window asks for them. New functions that
  open something and take a `window` need the same check. `multi_workspace.rs` has it too.
- `register_action` in `workspace.rs` passes actions that the chat window doesn't handle on to the
  code window, so new actions work without a change here.
- `agent_panel.rs`: `move_to_window` makes the views again, because editors and focus belong to the
  window that they were made for. Public functions that make a view start with
  `is_hosted_elsewhere`.
- `conversation_view.rs`: `move_out` and `move_in` hand over the running thread. A view that was
  moved must not close its session when it goes, or Claude stops in the middle of its work.

## Windows

The work happens on a Windows PC, on the branch `windows` (from `dev`). The Mac keeps its own copy for
Mac builds, and both stay in sync through GitHub. The findings below come from reading the code on
2026-12-25. **Kade was never compiled for Windows**, so step 1 can find more.

### What is broken

| | Problem | Where |
| --- | --- | --- |
| Serious | Kade shares its settings and data folders with Zed, because `APP_NAME` is "Zed". On the Mac only the settings folder is separate (`~/.config/zed-fork`). Zed rejects settings that only Kade knows | `crates/paths/src/paths.rs` |
| Serious | The check for an instance that is already running uses the name of Zed's development build, so opening one can bring up the other | `app_identifier` in `crates/release_channel/src/lib.rs`, `crates/zed/src/zed/windows_only_instance.rs` |
| Serious | The installer, the `.ico` files, the version details and the app ID are Zed's. The app ID in the installer must match `app_id` in `release_channel` | `script/bundle-windows.ps1`, `crates/zed/resources/windows/`, `crates/windows_resources` |
| Serious | Chats look for `claude`, not `claude.exe`, and read the version from the target of a link, which Windows may not have. Then the older copy inside the adapter runs | `crates/project/src/claude_executable.rs` |
| Serious | Completions look in `.local/bin/claude` without `.exe` when Claude Code is not in PATH. If npm's `claude.cmd` is found, check that the long arguments get through | `claude_program` in `crates/claude_completion/src/session.rs` |
| Medium | The search panel, chat window, Jira, pull requests, attaching files and staging single lines have no shortcuts | `assets/keymaps/default-windows.json` |
| Medium | "Find in Folder" gives a path with `\`, and `literal_folder` only splits at `/`, so an ignored folder is not recognized | `crates/search/src/search_panel.rs` |
| Medium | Some of our tests use paths like `/project` without `path!` | Mostly `sidebar`, `jira` and `pull_requests` |
| Missing | PDFs, videos and HEIC photos use macOS decoders. Elsewhere `can_open` and `can_play_video` return false. See step 6 | `crates/media_viewer`, `crates/project/src/image_store.rs` |
| Missing | Spotify is controlled with AppleScript, so its button stays hidden. See step 6 | `crates/spotify` |

GitHub accounts, pull requests and Jira look prepared for Windows, but were never tried there. The chat
window has its own title bar and window buttons, which need a try too.

### Steps

1. **Compile.** `cargo check -p zed`, then fix the errors. Run the tests of the crates that changed.
2. **Make it Kade.** Its own folders, instance name, app ID, icon and installer, so that it can be
   installed next to Zed. Don't change the folders on the Mac: people have their chats there.
3. **Claude.** Find Claude Code, then try signing in, chats and completions.
4. **The rest of the list:** shortcuts, search paths and tests.
5. **Try everything by hand:** the chat window, the installer, updating over an older version, and
   Kade next to Zed. Everything that needs no code of its own has to work here: the search panel with
   replace, the chat list, diffs, images in commits, Jira, pull requests and the icons.
6. **Everything the Mac version has.** The user wants the same features on Windows, so these are part
   of the job. One at a time, in this order, each tried by the user before the next:
   1. PDFs
   2. Spotify
   3. HEIC and AVIF photos
   4. Videos, in files and in Jira issues

### What makes it Kade on Windows

Only the Dev channel changes, and nothing changes on the Mac.

- Folders are `%APPDATA%\Kade` and `%LOCALAPPDATA%\Kade`. `APP_NAME` stays "Zed", because it has to
  match the name of the binary.
- The instance name is `Kade-Editor-Dev` and the app ID is `Kade.Kade`.
- The installed program is `Kade.exe` and the command is `kade`, so that neither overwrites what an
  installed Zed registers. This is an exception to keeping the `zed` command.
- The installer has its own ID, shows no Zed terms, and leaves `zed://` links to Zed. It is not
  signed.

### Found while trying it and in a review (2026-12-25)

Fixed, but not tried by the user yet:

- "Move Back" and the usage button in the chat window: Windows drags the window by any press in the
  title bar that nothing takes. Anything new in a title bar needs
  `on_mouse_down(.., cx.stop_propagation())` around it.
- Several copies of Kade ran at once, because the Dev channel skipped the check. Release builds check
  now. Debug builds still don't, and have an instance name of their own.
- The automatic Claude account ran the copy inside the adapter instead of the user's Claude Code.
  This is only changed on Windows. **The Mac does the same**, so decide there whether to change it.
- Chats started in a terminal were missing from the list, because of the `\\?\` in front of paths.
- Most features had no shortcut on Windows. They do now, see `docs/kade/shortcuts.md`.
- A second Claude account needed Node.js. On Windows it runs on the one that Kade downloads.
- The new version notice for Claude Code didn't appear for the automatic account. Only changed on
  Windows, because the Mac doesn't run the user's own Claude Code there.
- Links to files in a chat showed `/C:/...`.
- Language servers kept running after Kade was closed, which wasted memory and blocked builds.
- New installs on Windows use Kade Mocha Dark as their dark theme.
- Messages called the app Zed, on the Mac too. The name stays where it means Zed itself: its
  account, plans and hosted models, the Zed Agent, its keymap and the names of commands.

Still to do:

- **Shortcuts** for Spotify, and for zoom and play in the media viewer, come with step 6.
- **Updating inside Kade and "Open with" in Explorer** still look for `Zed.exe`
  (`auto_update_helper`, `explorer_command`). Look at both with the installer.
- **Three Jira tests about videos** are skipped outside the Mac. Turn them on again with step 6.
- **Installer:** `script/bundle-windows.ps1` needs PowerShell 7 and Inno Setup 6, and was never run.
  `script/smoke-windows-installer.ps1` still expects Zed's names, but only runs in GitHub Actions.
- **Docs:** the README says that Kade needs a Mac. Change it with the first Windows release.
- **The built-in `gh`:** `cli_follows_repository` only recognizes a script, not a `gh.exe`.

Close Kade before building it if it has this repository open. Its language server keeps files in
`target` open, and the build then stops with `LNK1104`.

### `gh` follows the project's account

Wanted by the user, design agreed, not built: `gh` in Kade's terminals and Claude chats acts as the
account chosen for the current repository, on both the Mac and Windows. Today that comes from a
wrapper script that only exists on the user's Mac. Kade's own pull requests already use the right
account (`github_token` in `git_ui/src/github_account.rs`).

Kade ships a small `gh` of its own and puts it first in PATH, only in its terminals and chats. On
each run it looks up the repository's account and runs the real `gh` as that account. `gh auth`
commands pass through unchanged. Build it after step 3, and have the user try it on the Mac.

### Shortcuts to build in

Kade's extra shortcuts (chats, projects, Git and a few that match VS Code) are not part of the app:
each user copies them from `docs/kade/keymap.json` into their own keymap, and they use `cmd`. On
Windows they are built in now, with keys that the user approved. The Mac is unchanged.

`script/limit-target-size.ps1` is the Windows version of the script that keeps `target` small.

### The features that need Windows code

The screens are shared, and only the part that talks to the system is missing. Keep it that way: put
the Windows part behind the same functions instead of copying a view. The suggestions below are not
tried yet, so test each one with a small program before building on it.

- **PDFs:** `pdf.rs` needs the page sizes and a picture of a page (`read_page_sizes`, `draw_page`).
  Windows has `Windows.Data.Pdf` for both.
- **Spotify:** `run_script` in `player.rs` returns the state and runs play, pause, next, previous,
  seek and shuffle. `GlobalSystemMediaTransportControlsSessionManager` can do this for the app that
  is playing, without a login, and reports changes, which `playback_changes.rs` needs. Only use the
  session that belongs to Spotify, never the one of a browser. Find out early:
  - whether Spotify accepts seeking and shuffle this way. If not, use the Web API after a login
  - where the cover comes from: Windows gives a picture, the player expects an address
  - how to get the address of the song (`spotify:track:...`), which the heart needs. Windows only
    gives names, so ask the Web API for the current song, and hide the heart without a login
  The login, playlists, Liked Songs and search use the Web API and should work unchanged.
- **HEIC and AVIF photos:** `convert_to_tiff` in `image_store.rs`. Windows Imaging Component reads them if
  the free "HEIF Image Extensions" from the Microsoft Store are installed. HEIC can also need the "HEVC
  Video Extensions", which cost a little on some PCs. Without them, say in the tab what is missing.
- **Videos:** the most work. `Player` in `video.rs` plays, seeks and hands over frames. Media Foundation
  can do that. gpui's `surface` element only exists on Apple systems, so frames have to become images
  first. Check early whether that is fast enough for a full screen video. Jira videos also stream
  from an address (`from_url`). Until this works, videos open in their normal app.

Not decided yet: builds with GitHub Actions. Actions is turned off for the repository, and Zed's own
workflows are still in `.github/workflows`, so nobody turns it on without asking the user.

### Setting up

- What to install: `docs/src/development/windows.md`. Skip PostgreSQL.
- Clone to a short path such as `C:\kade`, with `git config --global core.longpaths true`.
- Until step 2 is done, start Kade with a folder of its own:
  `cargo run -- --user-data-dir C:\kade-data`.
- Cargo never cleans up `target`. Watch its size: it passed 50 GB on the Mac.
- If the download of `webrtc-sys` times out, build again.

### Working with the user

- Discuss first. For anything visible, show a mockup and wait for a yes. Then build once.
- Don't start long builds until the user says so. Commit and push only when asked, with one commit per
  feature.
- Short answers in plain language. Say clearly what was not tested.
- The repository is public: no names, email addresses, tokens or other private details in it.
- `windows` will be merged into `dev`, so it has to work on both the Mac and Windows. The user
  handles the Mac side on their Mac, including the check before the merge.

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
- `crates/media_viewer` shows PDFs (CoreGraphics) and videos (AVFoundation) with the system's own
  decoders, so it only works on macOS and only for formats that macOS supports: not WebM or MKV.
  HEIC and AVIF photos are converted in `project/src/image_store.rs` and use the image viewer.
- Switching the GitHub account writes only to the repository's own git config, and git then asks `gh`
  for the token.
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
- The user wants the whole project folder to stay at 30 to 40 GB. Run `script/limit-target-size`
  after building. `.cargo/config.toml` also turns off incremental builds and most debug information.
- Before each commit: tests of the crates that changed, `./script/clippy`, `cargo fmt --check`.
- `extensions_ui` test `test_suggestion_returns_after_failed_install` fails on this machine. The
  cause is probably local, but that is not confirmed.
- `~/.local/bin/gh` is a wrapper that runs `gh` as the account chosen for the current repository, the
  same setting that Kade's account menu writes. Shells that do not load `~/.zshrc` may miss it, so
  check with `gh api user --jq .login` first. Never use `gh auth switch`. Push only when asked.
- Never remove the two review lines at the top of `README.md` (see `AGENTS.md`).
