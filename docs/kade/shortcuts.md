# Kade shortcuts

Print the [one-page cheat sheet](./shortcuts.pdf).

⌘ Cmd · ⌥ Option · ⌃ Control · ⇧ Shift

These assume the VS Code keymap plus the extras in [keymap.json](./keymap.json). Shortcuts in **bold** differ from Kade's default keymap. To set it up:

1. Add `"base_keymap": "VSCode"` to `~/.config/zed-fork/settings.json`.
2. Add the entries of [keymap.json](./keymap.json) to `~/.config/zed-fork/keymap.json`.

## Find and open

| Action | Shortcut |
|---|---|
| Open file | `⌘P` |
| Run any command | `⌘⇧P` |
| Symbol in file | `⌘⇧O` |
| Symbol in project | `⌘T` |
| Go to line | `⌃G` |
| Find in file | `⌘F` |
| **Replace in file** | `⌥⌘F` |
| Find in project | `⌘⇧F` |
| Replace in project | `⌘⇧H` |
| Recent projects | `⌃R` |

## Edit

| Action | Shortcut |
|---|---|
| Select next match | `⌘D` |
| Select all matches | `⌘⇧L` |
| Move line | `⌥↑` / `⌥↓` |
| Copy line | `⌥⇧↑` / `⌥⇧↓` |
| Delete line | `⌘⇧K` |
| Comment | `⌘/` |
| Add cursor above / below | `⌥⌘↑` / `⌥⌘↓` |
| **Format file** | `⌥⇧F` |
| **Word wrap** | `⌥Z` |
| Fold / unfold | `⌥⌘[` / `⌥⌘]` |

## Code

| Action | Shortcut |
|---|---|
| Go to definition | `F12` |
| **Find references** | `⇧F12` |
| **Go to implementation** | `⌘F12` |
| **Go to type definition** | `⌥⌘F12` |
| Rename | `F2` |
| Quick fix | `⌘.` |
| Next / previous problem | `F8` / `⇧F8` |
| Back / forward | `⌃-` / `⌃⇧-` |

## Layout

| Action | Shortcut |
|---|---|
| Left sidebar | `⌘B` |
| Right sidebar | `⌥⌘B` |
| Bottom panel | `⌘J` |
| Terminal | `` ⌃` `` |
| Files | `⌘⇧E` |
| Git | `⌃⇧G` |
| Problems | `⌘⇧M` |
| Split editor (terminal too) | `⌘\` |
| Close / reopen tab | `⌘W` / `⌘⇧T` |
| Switch tab | `⌃Tab` |
| Settings | `⌘,` |
| Edit shortcuts | `⌘K` then `⌘S` |

## Chats and projects

| Action | Shortcut |
|---|---|
| **Go to chat** | `⌃⌘I` |
| **New chat (new folder in file list)** | `⌥⌘N` |
| **Next / previous chat** | `⌃⌘]` / `⌃⌘[` |
| **Next / previous project** | `⌃⌘⇧]` / `⌃⌘⇧[` |
| Show or hide chat list | `⌥⌘J` |
| Send selected code to chat | `⌘⇧.` |
| Allow once | `⌘Y` |
| Allow always | `⌥⌘Y` |
| Reject | `⌥⌘Z` |
| Change mode | `⇧Tab` |
| Change model | `⌥⌘/` |

## Git: ⌘K, then G, then…

| Action | Shortcut |
|---|---|
| **Push** | `P` |
| **Pull** | `L` |
| **Fetch** | `F` |
| **Sync** | `S` |
| **Branches** | `B` |
| **Changes** | `D` |
| **History** | `H` |
| Stage file (in Git panel) | `Space` |
| Commit (in Git panel) | `⌘Enter` |

Different from VS Code: `⌘⇧B` opens the outline. Run a task with `⌘⇧R`.
