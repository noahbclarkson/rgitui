# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

rgitui is a GPU-accelerated **desktop** Git client (not a TUI, despite the name) built on GPUI — Zed's UI framework, pinned to a specific Zed git rev in the root `Cargo.toml`. Rust toolchain is pinned to 1.100.0 via `rust-toolchain.toml`.

## Commands

```bash
cargo build                                            # debug build
cargo run                                              # run the app (or: cargo xt — alias for run --package rgitui --)
cargo run -- /path/to/repo                             # open a specific repository
cargo fmt --all                                        # format
cargo clippy --workspace --all-targets -- -D warnings  # lint (CI fails on any warning)
cargo test --workspace                                 # all tests
cargo test -p rgitui_git                               # tests for one crate
cargo test -p rgitui_git test_name                     # a single test
```

CI (`.github/workflows/ci.yml`) runs fmt-check, clippy `-D warnings`, and tests on Linux/Windows/macOS. Workspace lints deny `dbg!` and `todo!`. Most tests are plain `#[test]` on pure helper functions and need no display; the one integration test is `crates/rgitui/tests/integration_test.rs`.

## Architecture

Crate dependency direction: `rgitui` (binary) → `rgitui_workspace` → {`rgitui_git`, `rgitui_diff`, `rgitui_graph`, `rgitui_ai`, `rgitui_ui`} → {`rgitui_settings`, `rgitui_theme`, `rgitui_i18n`}.

### Boot (`crates/rgitui/src/main.rs`)

`main()` builds a `gpui::Application` with embedded assets (RustEmbed), initializes `rgitui_theme::init` and `rgitui_settings::init`, resolves which repos to open (CLI arg → active saved workspace → cwd), and creates the root view `AppRoot`, which shows a splash screen then swaps in the `Workspace` entity. The window's build closure creates only `AppRoot` and the splash; the `Workspace` (and with it every repository open) is created after the first frame has been presented, so the window never shows as an empty frame. `startup: <stage> at N ms` lines at info level time each stage. `SettingsState::mark_startup()` detects unclean exits and drives crash recovery via workspace snapshot restore.

### State management (`crates/rgitui_workspace/`)

`Workspace` (`src/workspace/mod.rs`) is the root GPUI entity. It owns `Vec<ProjectTab>` — one per open repo — and each `ProjectTab` holds an `Entity<T>` for every panel: `GitProject`, `GraphView`, `DiffViewer`, `Sidebar`, `DetailPanel`, `CommitPanel`, `Toolbar`, blame/history/reflog/bisect views, plus per-tab LRU `ViewCaches`. Cross-cutting state is grouped in `src/workspace/state.rs` (`LayoutState`, `DialogState`, `OverlayState`, `OperationState`, `FocusState`).

**Communication pattern**: every child entity implements `EventEmitter<XxxEvent>`; the Workspace subscribes in `src/workspace/events.rs` (`subscribe_xxx` functions, wired per-tab in `tabs.rs`), reads children with `.read(cx)`, and pushes updates with `.update(cx, ...)`. Spawned async tasks capture `WeakEntity` handles.

Example flow: `GraphView` emits `CommitSelected(oid)` → `subscribe_graph` spawns `rgitui_git::compute_commit_diff` on the background executor → result applied on the UI thread via `diff_viewer.update(cx, |dv, cx| dv.set_diff(...))`.

### Git layer (`crates/rgitui_git/`)

`GitProject` (`src/project/mod.rs`) is the central entity; it caches a repo snapshot (branches, tags, remotes, stashes, worktrees, status, recent commits) and emits `GitProjectEvent` (`StatusChanged`, `HeadChanged`, `RefsChanged`, `OperationUpdated`, ...). Operations are split across `src/project/{local_ops,network,rebase,bisect,blame,file_history,reflog,submodule,search,diff,refresh,auth,watcher}.rs`.

- **git2 vs CLI**: local operations use git2 (libgit2). Network/auth operations (fetch, pull, push) shell out to the `git` CLI via `run_git_network_command` in `src/project/auth.rs`; `search.rs` shells out to `git grep`.
- **Pull and uncommitted changes**: `run_pull` (`network.rs`) takes a `PullLocalChanges` — let git decide (the default), `--autostash`, or refuse up front — from the `pull_local_changes` setting or the explicit *Pull with AutoStash* command, and reports a refusal caused by uncommitted changes as typed data (`GitOperationUpdate::pull`), which is what makes the failure banner offer the autostash retry. When git autostashes and then stops on a conflict it parks the stash in `MERGE_AUTOSTASH` or `rebase-merge/autostash`, not in the stash list, and only git's own continue/abort reapply it. Any path that concludes or aborts an operation with libgit2 must go through `autostash.rs` (`pending_autostash` before, `restore_autostash` after; `keep_pending_autostash` before a libgit2 reset, which clears that state too) or the user's changes are stranded. Rebases are aborted with `git rebase --abort`; libgit2 cannot open a rebase the CLI started.
- **Async pattern** (the threading rule for the whole app): never do git2/FS/HTTP work on the UI thread. Ops call `begin_operation(...)` (monotonic id, emits `OperationUpdated`), do the heavy work in `cx.background_executor().spawn(...)` producing a `Send` `RefreshData` snapshot, then apply it on the UI thread inside `this.update(...)` via `apply_refresh_data`, which bumps `refresh_generation` (stale async results are dropped by comparing generations). An operation finishes through `operation_refresh` / `apply_operation_refresh` (`refresh.rs`): the cached gather, a commit limit of at least what is already loaded, the author filter kept, and ahead/behind left to `refresh_ahead_behind`. Don't call the full `gather_refresh_data` from a new operation.
- **File watcher** (`src/project/watcher.rs`): a `notify` watcher and a background loop (`WatchLoop`, 300ms tick) that touches the UI thread only to apply a refresh. Each event marks the checkout that owns it, and each checkout's git directory is fingerprinted on its own, so a refresh reads the status of the checkouts that changed and reuses the rest; branches, tags, remotes, stashes and the worktree list are reread only when their key changes. Refreshes are single-flight with a gap of `gather_floor` (at least 300ms, 1.5x the last gather). A project whose tab is not in front (`GitProject::set_active`, set by `Workspace::set_active_tab` — route every tab switch through it) only keeps its dirty marks and refreshes when brought forward. Cached refreshes share `RefreshCaches` (`src/project/refresh.rs`): per-worktree status, merged and ahead/behind answers keyed on tips, and the last commit list, which is handed back without running `git log` while the refs, HEAD, limit and author filter are unchanged. That list is also saved to disk (`history_cache.rs`, same key) and restored on open. Don't start `git` subprocesses on paths that run per keystroke or per file save; key them on what they depend on, or wait for the input to settle (blame/history prefetch waits 250ms).
- **Undo**: `UndoStack` in `rgitui_workspace/src/workspace/undo.rs` — pure and unit-tested, 20-entry cap, 10 min TTL; each entry stamps repo+worktree paths so undo routes to the originating tab. An entry is pushed only once the operation's `Task` resolves `Ok` (`push_undo_after`, `push_head_undo`), which also puts an Undo button on the success toast. What to reverse is a `rgitui_git::Reversal` (`project/reversal.rs`), which records the ref and commit the operation left behind, refuses when they have moved on, and never discards uncommitted work. Stashes are named by oid, never by position, and stash and reset run through the `git` CLI (filters, LFS, sparse checkouts, a rebase or bisect in progress).

### Rendering crates

- `rgitui_diff` (`src/lib.rs`): `DiffViewer` receives a `FileDiff` via `set_diff`; precomputes rows per `DiffDisplayMode` (Unified/SideBySide/ThreeWay) into a virtualized list; a display cache bounded in bytes; syntect highlighting loaded off the UI thread, stored as compact runs against a per-diff palette (`styled.rs`), with `similar`-based intra-line word-diff merged on top. A line is drawn up to 4,000 bytes (`styled::clip`); anything that needs the whole line — copy, staging, *Show full line* — reads it from the `FileDiff`, never from a display row. Diffs travel as `Arc<FileDiff>`. Emits stage/unstage hunk/line request events back to the workspace.
- `rgitui_graph` (`src/lib.rs`): `GraphView` renders lane layout computed in `rgitui_git::compute_graph` (`src/graph.rs`); rows in a `uniform_list`, drawn per row with `gpui::canvas`. Straight lanes, dots and rings are quads (`paint_vertical_lane`, `src/paint.rs`); only curves use `PathBuilder`, and nothing a row paints may leave its bounds. Each separate run of paths costs gpui a full-window MSAA render pass, and painting into a neighbouring row chains draw order down the list so runs stop merging — together these made the graph GPU-bound on integrated GPUs.

### UI, theme, settings, AI

- `rgitui_ui`: flat re-exported component library (Button, Modal, TextInput, Toast, ContextMenu, ...). Layout uses `h_flex()`/`v_flex()` helpers. **Gotcha**: `h_flex()` is `flex_row().items_center()` (`rgitui_theme/src/theme.rs:287`) — the forced vertical centering is a recurring cause of broken scroll containers and misaligned children; use `div().flex().flex_row()` when you don't want centering.
- **Scrolling**: everything that scrolls shows a scrollbar while it overflows. Wrap a scrolling `div` in `scrollable("id", div)` (`rgitui_ui/src/scrollbar.rs`) instead of calling `overflow_y_scroll()` on it; next to a `uniform_list`, or a `div` whose `ScrollHandle` the view keeps, add `Scrollbar::vertical("id", handle.clone()).overlay()` as a later sibling. The overlaid bar places itself from the handle's viewport and takes no room in the layout. A list that sits beside other scrollbars (the sidebar's sections) uses a bar in a track of its own instead, shown only while the list overflows.
- `rgitui_theme`: `ThemeState` is a GPUI `Global`; access in render code via `cx.theme()`, `cx.colors()`, `cx.status()` (semantic tokens). Built-in themes are palettes in `src/builtin.rs`, turned into the full token set by `palette.rs` (`colors.rs` holds the token structs); user themes load from JSON.
- **Visual foundation** — use these instead of literal values:
  - Code font: `.code_text(cx)` for code, diffs, blame and search results (family and the code font size setting); `.code_font_family(cx)` for a hash or path inside UI chrome (keeps the surrounding size). Both need `use rgitui_theme::{ActiveTheme, StyledExt}` and honour the ligature setting; never `.font_family("Lilex")`. Lower level: `cx.typography().code_font()`, `.code_font_size()`, `.code_scale()`.
  - Heights that hold text grow with the UI font size: `.h(rems_from_px(26.))`, or `scaled_px(26., window.rem_size())` where `Pixels` are needed (a `uniform_list` row, a canvas). A list row that also shows code takes `crate::row_height::code_row_height` in `rgitui_workspace`. Keep `uniform_list` rows one height: scale the constant, never let rows size themselves.
  - Text: `Label::new(t).caption()` (12px), `.body()` (14px), `.title()` (15px semibold: panel, card and dialog names), `.heading()` (18px semibold: the top of a page).
  - Buttons: `Button::new(id, label).style(ButtonStyle::Primary)` for the one action that completes a surface, without `.color()`; a destructive confirm is `ButtonStyle::Tinted(TintColor::Error)` instead.
  - Corners: `.rounded_small()` (chips, badges, inputs), `.rounded_medium()` (buttons, rows), `.rounded_large()` (overlays and cards); `Radius::SMALL/MEDIUM/LARGE` where a value is needed.
  - Overlays: `overlay_card(id, cx)` + `OverlayHeader` inside `overlay(id, placement, card)` for anything drawn over the window that is not a form dialog (`Modal`/`Dialog` already use it); it brings the backdrop and the entrance.
  - Colours: `colors.accent`, `accent_hover`, `accent_active`, `on_accent`; graph lanes through `cx.colors().lane(i)`.
- `rgitui_settings`: `SettingsState` global; config at `dirs::config_dir()/rgitui/settings.json`, written by a dedicated writer thread (non-blocking `save()`). Secrets go through the OS keychain (`keyring` crate). Also stores workspace snapshots and the clean-exit flag.
- `rgitui_i18n`: `t!("key")` / `tp!("key", count)` return a `SharedString`, so any `rgitui_ui` builder accepts them directly. Keys and argument names are checked against `src/en.rs` at compile time; `key!("…")` does the same for a key stored as data and translated later with `translate`. English is the source of truth in `src/en.rs` (Rust, always present); translations are JSON under `assets/locales/`, embedded at build time, with user files from `dirs::config_dir()/rgitui/locales/` layered over them. The catalogue is a process-wide `RwLock`, not a GPUI global, so `t!` works off the UI thread. `set_language(cx, …)` refreshes every window and replaces the `ActiveLanguage` global. **Translate in `render`**: text built once and kept in an entity stays in the old language unless its owner observes `ActiveLanguage` and rebuilds it. Input placeholders take a message key instead — `TextInput::set_placeholder_message(key!("…"))` — and translate themselves when drawn. Write whole sentences with named placeholders (`t!("graph.pending_on", branch = name)`), never fragments glued with `format!`, and use `tp!` for anything with a count. Adding a UI string means adding a key to `en.rs` first; the crate's tests reject locale files with keys or placeholders English does not have, and English keys no code uses.
- `rgitui_ai`: `AiGenerator` entity; provider dispatch by settings string (Gemini, OpenAI-compatible, DeepSeek, Anthropic) in `generate_commit_message_with_tools`, with optional agentic tool-calling defined in `tools.rs`.
- **GitHub data** (`rgitui_workspace/src/github_data_service.rs`, `github_feed.rs`): pull request and issue panels load through `GithubDataService`, which shows what is cached (memory, then `dirs::cache_dir()/rgitui/github/`) and revalidates with ETags. A panel talks to GitHub only while it is visible in the active tab; `configure_github_panels` sets the repository and token and never fetches. Avatars resolve through a bounded queue (`avatar_resolver.rs`) and are kept on disk (`avatar_image_cache.rs`). Anything new that makes a request should follow the same shape: cached answer first, conditional request after, nothing from a hidden panel or a background tab.

### Conventions

- Entities are named `XxxView`/`XxxPanel`/`XxxDialog`, each with a sibling `XxxEvent`; workspace subscriptions live in `workspace/events.rs`.
- Errors surface to the user as toasts (`Workspace::show_toast`) via failed `OperationUpdated` events; write user-facing error strings as actionable sentences at the git layer. Operation summaries and details are `rgitui_i18n::Message`s built with `msg!`/`msgp!` (they can be built on background threads), and a user-facing error is `messages::error(msg!(…))`; the workspace translates them where it shows them. Raw git output goes in as `Message::verbatim`. Outcomes travel as typed values, never as prefixes matched in the text.
- Shared snapshots are `Arc`-wrapped rather than cloned.
- Prefer extracting view logic into pure, GPUI-free helper functions so it can be unit-tested without a display.
