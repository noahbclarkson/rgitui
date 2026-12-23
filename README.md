<p align="center">
  <img src="assets/icons/app-icon-256.png" width="112" alt="rgitui logo" />
</p>

<h1 align="center">rgitui</h1>

<p align="center">
  <strong>A fast, native Git client for the desktop.</strong><br />
  Written in Rust on <a href="https://www.gpui.rs/">GPUI</a>, the GPU-accelerated UI framework behind <a href="https://zed.dev">Zed</a>.
</p>

<p align="center">
  <a href="https://github.com/noahbclarkson/rgitui/actions/workflows/ci.yml"><img src="https://github.com/noahbclarkson/rgitui/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/noahbclarkson/rgitui/releases/latest"><img src="https://img.shields.io/github/v/release/noahbclarkson/rgitui?label=release&color=blue" alt="Latest release"></a>
  <a href="https://github.com/noahbclarkson/rgitui/releases"><img src="https://img.shields.io/github/downloads/noahbclarkson/rgitui/total?color=orange" alt="Downloads"></a>
  <a href="https://github.com/noahbclarkson/rgitui/stargazers"><img src="https://img.shields.io/github/stars/noahbclarkson/rgitui?color=yellow" alt="Stars"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#keyboard">Keyboard</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="#contributing">Contributing</a>
</p>

![rgitui showing a commit graph with three worktrees in progress, a commit's details, its diff, and the changes waiting to be committed](assets/screenshots/main.png)

rgitui is a desktop Git client that draws its whole interface on the GPU. There is no Electron and no web view: it is a native app in a download of about 20 MB, and every Git operation runs off the UI thread, so the window stays responsive while a large repository loads, fetches or diffs.

> [!NOTE]
> rgitui is pre-1.0 and moving quickly. Expect the odd rough edge and some changes between releases. If you hit one, please [open an issue](https://github.com/noahbclarkson/rgitui/issues); it helps a great deal.

## Why rgitui

**Native and GPU-rendered.** The interface is built on GPUI, the framework Zed uses for its editor. Scrolling a long history, dragging a panel edge or stepping through commits is drawn by the GPU, and nothing that touches Git, the disk or the network is allowed on the UI thread.

**Built for worktrees.** Each worktree's uncommitted work appears as its own row in the commit graph, so you can see three branches in progress at once (as in the screenshot above). A *Worktrees* tab shows how far each one is from the main branch and which have changed since you last looked, and *Review changes* shows everything a worktree has that main does not. Commits written with an AI agent are marked in the graph and can be filtered, which helps if you run coding agents in parallel worktrees.

**Fast on large repositories.** History is cached on disk and shown the moment a repository opens. Saving a file refreshes only the checkout that changed. Diffs for the commits around your selection are prepared ahead of you. The numbers come from a benchmark harness that ships in the repository ([docs/PERFORMANCE.md](docs/PERFORMANCE.md)): on a generated 20,000-commit repository, the first commits are on screen in about half a second.

**Keyboard and mouse, equally.** Every command is in the command palette (`Ctrl+Shift+P`). Lists move with `j` and `k`. Every shortcut can be rebound in a `keymap.json` that reloads when you save it, and `?` opens a cheat sheet built from the bindings you actually have.

**Yours to shape.** 24 built-in themes, a live theme editor, and an importer for Zed theme files. Set an accent colour, the UI and code fonts, the density, and which panels are visible, or go to a focus mode with only the diff.

**Private by default, AI only if you want it.** No account, no subscription, no telemetry. Author avatars are off by default, so opening a repository makes no avatar requests until you enable *Fetch Author Avatars* in Settings; when enabled, avatars come from GitHub no-reply addresses or Gravatar hashes, never a plaintext email search on GitHub. Images in pull request, issue and comment Markdown are also off by default until you enable *Load Remote Markdown Images*, and repository Markdown previews always stay local. AI commit messages do nothing until you add your own key, and work with Gemini, OpenAI, Anthropic, DeepSeek, OpenRouter or a local model through Ollama, LM Studio or llama.cpp. Tokens are kept in your operating system's keychain.

**Open source.** MIT licensed and built in the open, with a detailed changelog and a documented codebase. See [Contributing](#contributing).

## Features

### History

- **Commit graph** with curved, angular or rail-style lanes, author avatars or plain dots, and ref labels for branches, remotes and tags
- **Search** the graph (`Ctrl+F`) or the contents of the whole repository (`Ctrl+Shift+F`, through `git grep`)
- **Blame** and **file history** for any file, following renames, loaded ahead of time for the file you are looking at
- **Reflog** browser that can check out or reset to any entry
- **Branch health** panel showing which branches are merged, stale or diverged
- **Filters** for your own commits and for commits written with an AI agent

### Changes and commits

- **Stage, unstage and discard** whole files, hunks or single lines
- **Commit and amend** with your Git hooks running as Git runs them (and a *Skip hooks* box for when you need it)
- **Signing** with GPG or SSH, following your Git configuration
- **Commit message help**: length guides at 50 and 72 characters, co-authors, and a pasted message split into summary and description
- **AI commit messages** from the staged diff, with *Suggest 3* for alternatives and your own instructions, language and style
- **Stashes** with a message, with or without untracked files; pop, apply, drop, or turn one into a branch
- **Undo** for commits, amends, merges, cherry-picks, reverts, discards, resets, applied hunks, and deleted branches, tags and stashes

### Diffs

- **Unified, split and whole-file** views, with word-level or character-level changes highlighted inside each line
- **Syntax highlighting** that follows the theme
- **Text selection** in the diff, with *Copy as Patch*, *Copy New Lines Only* and more
- **View options**: line wrap, visible whitespace, ignore whitespace, context lines, tab width and diff algorithm
- **Images** shown before and after, side by side
- **Markdown and SVG preview**, with changed blocks tinted
- **Apply or revert** lines, a hunk or a file from any commit or stash in your working tree

### Branches, merges and rewriting history

- **Branches**: create, switch from a searchable picker, rename, delete and merge; **tags**, annotated or lightweight
- **Interactive rebase**: pick, reword, squash, fixup and drop, reordered by dragging
- **Squash** a selection of commits straight from the graph
- **Cherry-pick, revert and reset** (soft, mixed, hard), and **bisect**
- **Three-way conflict resolver**: take current, incoming or both for each conflict, choose a side for a whole file, or hand the file to your editor, then continue, skip or abort from the banner
- **Fetch, pull and push** with multiple remotes, auto-fetch on an interval, pull with autostash, merge or rebase when a pull has diverged, and force push with `--force-with-lease`

### Worktrees, submodules and sparse checkouts

- **Worktrees**: create, remove (with or without the branch), lock and prune; open one in a terminal or editor, or open a pull request from it
- **Submodules**: initialise and update
- **Sparse checkouts**: status, staging, stashing and checkout leave the files you left out alone

### GitHub

- **Sign in** with the device flow from Settings, or straight from a push that failed for authentication
- **Pull requests and issues** in their own panels, shown at once from a local cache and then refreshed
- **Create a pull request** from the toolbar, starting from the repository's template and against the upstream project of a fork, with an optional AI draft
- **View PR** in the toolbar when the current branch already has one

### Workspaces

- **Tabs** for several repositories at once, and **workspaces** that remember a set of them
- **Home screen** listing recent repositories with their branch, uncommitted changes, ahead and behind
- **Session restore**: the window reopens where and how you left it, including after a crash
- **Clone** a repository from a URL

### Customisation

- **Themes**: Catppuccin (all four), Tokyo Night, Nord, Gruvbox, Solarized, Rosé Pine, Dracula, One Dark and Light, GitHub Dark and Light, Everforest, Ayu Mirage, high-contrast pairs and more; *Auto* follows the system between a light and a dark theme of your choice
- **Theme editor** with live colour pickers, JSON export and import, and *Import Theme…* for Zed themes
- **Fonts**: IBM Plex Sans for the interface and a separate code font, both configurable, with optional ligatures
- **Keymap**: every shortcut rebindable, with a JSON schema for completion in your editor ([docs/KEYBINDINGS.md](docs/KEYBINDINGS.md))
- **Languages**: English and Simplified Chinese, with more welcome (see [Contributing](#contributing))
- **Reduce Motion** to turn off transitions

## Install

Download the latest build from the [Releases](https://github.com/noahbclarkson/rgitui/releases/latest) page.

| Platform | Download |
| --- | --- |
| **Windows** | `…-windows-setup.exe` (installer, adds `rgitui` to PATH) or `…-windows.zip` (portable) |
| **Linux** | `….AppImage`, `….deb`, or `…-linux.tar.gz` (x86_64; X11 and Wayland) |
| **macOS, Apple Silicon** | `…-aarch64-macos.dmg` |
| **macOS, Intel** | `…-x86_64-macos.dmg` |

Every release includes `SHA256SUMS.txt`. rgitui needs `git` installed and on your `PATH`.

Then open a repository from the home screen, or from a terminal:

```bash
rgitui /path/to/repo
```

**The builds are not code-signed.** On Windows, choose *More info* and then *Run anyway* in SmartScreen. On macOS, right-click the app and choose *Open*, or run `xattr -cr /Applications/rgitui.app`. The macOS builds get the least testing of the three; if one misbehaves, [building from source](#build-from-source) is reliable.

## Keyboard

The essentials. On macOS, `Ctrl` is `Cmd` except where noted.

| Key | Action |
| --- | --- |
| `Ctrl+Shift+P` | Command palette: every command, searchable |
| `Ctrl+O` | Open a repository |
| `Ctrl+H` | Home screen (`Ctrl` on macOS too) |
| `Ctrl+Shift+B` | Switch branch |
| `Ctrl+F` or `/` | Search the commit graph |
| `Ctrl+Shift+F` | Search file contents across the repository |
| `Ctrl+S` / `Ctrl+U` | Stage all / unstage all |
| `Ctrl+Enter` | Commit |
| `Ctrl+G` | Write the commit message with AI |
| `Ctrl+Z` | Undo the last git operation |
| `Ctrl+Alt+S` / `Ctrl+Alt+P` | Stash / pop the latest stash |
| `Ctrl+Shift+R` | Fetch |
| `j` / `k`, `g` / `Shift+G` | Move down / up, jump to first / last |
| `[` / `]` | Previous / next hunk |
| `s` / `u` | Stage / unstage the selected lines or hunk |
| `d`, `f` | Unified or split; whole file |
| `b`, `h` | Blame; file history |
| `Alt+1` … `Alt+4` | Focus the sidebar, graph, details or diff |
| `Ctrl+Alt+F` | Focus mode |
| `?` | Show every shortcut in force |

The full list, and how to rebind any of it, is in [docs/KEYBINDINGS.md](docs/KEYBINDINGS.md).

## Build from source

You need Git and [rustup](https://rustup.rs); the repository pins its own Rust toolchain, which rustup installs on the first build.

- **Windows**: Visual Studio Build Tools with the C++ workload
- **macOS**: Xcode Command Line Tools
- **Linux**: the packages below (Debian and Ubuntu names)

```bash
sudo apt-get install -y \
  build-essential cmake clang lld gcc g++ pkg-config \
  libasound2-dev libfontconfig-dev libfreetype-dev libgit2-dev \
  libglib2.0-dev libssl-dev libsqlite3-dev libva-dev \
  libvulkan1 libvulkan-dev libwayland-dev libx11-xcb-dev libxcb1-dev \
  libxkbcommon-x11-dev libxkbcommon-dev libxcomposite-dev \
  libxdamage-dev libxext-dev libxfixes-dev libxrandr-dev libxi-dev \
  libxcursor-dev libdrm-dev libgbm-dev libzstd-dev vulkan-tools
```

```bash
git clone https://github.com/noahbclarkson/rgitui.git
cd rgitui
cargo run --release                    # build and start
cargo run --release -- /path/to/repo   # open a specific repository
```

The first build compiles GPUI and takes several minutes. After that, changes build in seconds.

## How it is put together

A Cargo workspace of twelve crates, each with one job:

| Crate | What it does |
| --- | --- |
| `rgitui` | The binary: startup, window, splash screen |
| `rgitui_workspace` | The root view: tabs, sidebar, toolbar, panels, dialogs, command palette, keymap, GitHub panels |
| `rgitui_git` | Git itself: repository state, operations, the file watcher and its caches |
| `rgitui_graph` | The commit graph: lane layout and drawing |
| `rgitui_diff` | The diff viewer: unified, split, whole-file and three-way conflict views |
| `rgitui_ui` | The component library: buttons, inputs, menus, modals, scrollbars, toasts |
| `rgitui_theme` | Themes, colour tokens and typography |
| `rgitui_settings` | Settings on disk, keychain access, saved workspaces |
| `rgitui_ai` | Commit message generation and its providers |
| `rgitui_i18n` | Translations, checked against English at compile time |
| `rgitui_perf` | The benchmark and memory harness (not compiled into normal builds) |
| `rgitui_test_support` | Shared test fixtures |

A few rules hold the design together:

- **Nothing slow on the UI thread.** Git, disk and network work runs on a background executor and comes back as a snapshot. Results that arrive late are dropped rather than applied over newer state.
- **libgit2 where it is right, the `git` CLI where it is not.** Reading, staging and writing commits use libgit2 through `git2`. Whatever moves your checkout or talks to a remote (checkout, merge, rebase, stash, reset, fetch, pull, push) goes through your installed `git`, so it behaves exactly as it does in a terminal.
- **Refresh only what changed.** A file watcher marks the checkout an event belongs to, and branches, tags, stashes and status are reread only when what they depend on has changed.
- **Measure before optimising.** `rgitui_perf` replays scripted sessions through the app's real input path and reports frame times, latency and memory.

[CLAUDE.md](CLAUDE.md) has a longer tour of the code for contributors, human or otherwise.

## Contributing

Contributions are welcome, and there are useful ones at every size:

- **Report a bug or ask for a feature** in [Issues](https://github.com/noahbclarkson/rgitui/issues). A screenshot and your platform are enough to start.
- **Translate the interface.** A language is one JSON file in [`assets/locales/`](assets/locales/README.md) and needs no Rust. Partial translations are welcome; anything missing falls back to English.
- **Share a theme.** Build one in the theme editor, export it as JSON, and open a pull request.
- **Fix something.** Issues labelled [`good first issue`](https://github.com/noahbclarkson/rgitui/labels/good%20first%20issue) and [`help wanted`](https://github.com/noahbclarkson/rgitui/labels/help%20wanted) are good places to begin.
- **Test on macOS or Linux.** Most day-to-day development happens on Windows, so reports from the other two are especially valuable.

Before opening a pull request, run what CI runs:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

[CONTRIBUTING.md](CONTRIBUTING.md) covers setup and packaging in full, and the [changelog](CHANGELOG.md) records what each release changed.

If rgitui is useful to you, a star helps other people find it.

## Acknowledgements

rgitui stands on other people's work: [GPUI](https://www.gpui.rs/) and the [Zed](https://zed.dev) team, [libgit2](https://libgit2.org) and [git2-rs](https://github.com/rust-lang/git2-rs), [syntect](https://github.com/trishume/syntect) for syntax highlighting, [similar](https://github.com/mitsuhiko/similar) for word-level diffs, [Catppuccin](https://catppuccin.com) for the default theme, and the [IBM Plex](https://github.com/IBM/plex), [Lilex](https://github.com/mishamyrt/Lilex) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/) typefaces.

## License

[MIT](LICENSE)
