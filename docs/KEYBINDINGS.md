# Keyboard shortcuts

<!-- Generated from the `commands!` declaration in `crates/rgitui_workspace/src/keymap/registry.rs`. Do not edit by hand. -->

Every shortcut below is rebindable, and press `?` in rgitui to see the ones actually in force — that reference is generated from the same declaration as this page, so it follows your own keybindings rather than the defaults.

`secondary` is the platform's primary modifier: `cmd` on macOS, `ctrl` everywhere else. Commands marked _unbound_ have no default keystroke and are reached from the command palette (`secondary-shift-p`).

## Customising

Keybindings live in `keymap.json`, next to `settings.json` in rgitui's config directory:

| Platform | Path |
| --- | --- |
| Linux | `~/.config/rgitui/keymap.json` |
| macOS | `~/Library/Application Support/rgitui/keymap.json` |
| Windows | `%APPDATA%\rgitui\keymap.json` |

Run the **Open keymap.json** command from the palette, or use the button in the shortcut reference, to create the file with a commented example already in it and open it in your editor.

```jsonc
[
  {
    "context": "Workspace && !modal",
    "bindings": {
      // Rebind staging.
      "ctrl-alt-s": "rgitui::StageAll",
      // Remove a default binding.
      "secondary-s": null
    }
  }
]
```

The file is reloaded when you save it. Bindings you add win over the defaults. Two bindings on the same keystroke in overlapping contexts, or a binding that shadows the prefix of a chord, are reported as a toast and the losing binding is dropped rather than silently ignored.

`docs/keymap.schema.json` lists every action name with its description; associate it with `keymap.json` in your editor's JSON schema settings for completion and hovers.

## Workspace

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `secondary-shift-r` | `Workspace && !modal` | `rgitui::Fetch` | Download objects and refs from the tracked remote. |
| _unbound_ | — | `rgitui::Pull` | Fetch from and integrate with the tracked remote branch. |
| _unbound_ | — | `rgitui::PullAutostash` | Pull, stashing uncommitted changes first and reapplying them after. |
| _unbound_ | — | `rgitui::Push` | Update the remote ref along with associated objects. |
| _unbound_ | — | `rgitui::PushAll` | Push every open repository. |
| _unbound_ | — | `rgitui::PullAll` | Pull every open repository. |
| _unbound_ | — | `rgitui::ForcePush` | Overwrite the remote branch with the local one. |
| `secondary-enter` | `Workspace && !modal` | `rgitui::Commit` | Commit the staged changes using the message in the commit panel. |
| `secondary-s` | `Workspace && !modal` | `rgitui::StageAll` | Stage every change in the working tree. |
| `secondary-shift-s` or `secondary-u` | `Workspace && !modal` | `rgitui::UnstageAll` | Unstage everything currently staged. |
| `secondary-alt-s` | `Workspace && !modal && !TextInput` | `rgitui::StashSave` | Stash the working tree and index. |
| `secondary-alt-p` | `Workspace && !modal && !TextInput` | `rgitui::StashPop` | Apply the latest stash entry and drop it. |
| _unbound_ | — | `rgitui::StashApply` | Apply the latest stash entry and keep it. |
| _unbound_ | — | `rgitui::StashDrop` | Delete a stash entry. |
| `secondary-b` | `Workspace && !modal` | `rgitui::CreateBranch` | Create a new branch. |
| _unbound_ | — | `rgitui::DeleteBranch` | Delete a branch. |
| _unbound_ | — | `rgitui::RenameBranch` | Rename a branch. |
| _unbound_ | — | `rgitui::MergeBranch` | Merge another branch into the current one. |
| _unbound_ | — | `rgitui::CreateTag` | Create a tag. |
| _unbound_ | — | `rgitui::CreateWorktree` | Create a linked worktree. |
| _unbound_ | — | `rgitui::CreatePr` | Open a pull request for the current branch. |
| _unbound_ | — | `rgitui::CherryPick` | Cherry-pick the commit selected in the graph onto the current branch. |
| _unbound_ | — | `rgitui::RevertCommit` | Revert the commit selected in the graph with a new commit. |
| _unbound_ | — | `rgitui::InteractiveRebase` | Start an interactive rebase. |
| _unbound_ | — | `rgitui::DiscardAll` | Discard every uncommitted change. |
| _unbound_ | — | `rgitui::CleanUntracked` | Delete untracked files. |
| _unbound_ | — | `rgitui::ResetHard` | Reset the working tree and index to HEAD. |
| _unbound_ | — | `rgitui::AbortOperation` | Abort the merge, rebase, cherry-pick or revert in progress. |
| _unbound_ | — | `rgitui::ContinueMerge` | Continue the merge, rebase, cherry-pick or revert in progress. |
| `shift-d` | `Workspace && !modal && !TextInput` | `rgitui::ToggleDiffMode` | Switch the diff viewer between unified and side-by-side. |
| `shift-f` | `Workspace && !modal && !TextInput` | `rgitui::ToggleFileView` | Switch the diff viewer between a file's changes and the whole file. |
| `shift-m` | `Workspace && !modal && !TextInput` | `rgitui::TogglePreview` | Show the Markdown or SVG file in the diff viewer rendered, or as its source. |
| `secondary-shift-g` | `Workspace && !modal` | `rgitui::ToggleGraph` | Hide or show the commit graph, giving its space to the diff viewer. |
| `secondary-f` or `/` | `Workspace && !modal` or `Workspace && !modal && !TextInput` | `rgitui::Search` | Search the commit graph. |
| `secondary-g` | `Workspace && !modal` | `rgitui::AiMessage` | Generate a commit message with the configured AI provider. |
| `f5` | `Workspace && !modal` | `rgitui::Refresh` | Reload the repository state from disk. |
| `secondary-,` | `Workspace` | `rgitui::Settings` | Open the settings window. |
| `secondary-o` | `Workspace` | `rgitui::OpenRepo` | Open the repository picker. |
| `ctrl-h` | `Workspace && !modal` | `rgitui::WorkspaceHome` | Show the workspace home screen, or go back to the open tabs. |
| _unbound_ | — | `rgitui::RestoreLastWorkspace` | Reopen the most recently saved workspace. |
| `secondary-shift-o` | `Workspace && !modal` | `rgitui::SwitchWorkspace` | Switch to another workspace or a recent repository. |
| _unbound_ | — | `rgitui::NewWorkspace` | Start a new, empty workspace. |
| _unbound_ | — | `rgitui::RenameWorkspace` | Rename the open workspace. |
| _unbound_ | — | `rgitui::DeleteWorkspace` | Delete the open workspace. |
| _unbound_ | — | `rgitui::DuplicateWorkspace` | Copy the open workspace under a new name. |
| `secondary-alt-b` | `Workspace && !modal && !TextInput` | `rgitui::ToggleSidebar` | Show or hide the sidebar. |
| `secondary-alt-d` | `Workspace && !modal && !TextInput` | `rgitui::ToggleRightPanel` | Show or hide the right column: details, issues and the commit panel. |
| `secondary-alt-f` | `Workspace && !modal && !TextInput` | `rgitui::ToggleFocusMode` | Hide everything but the diff, or bring back what was hidden. |
| `?` | `Workspace && !TextInput` | `rgitui::Shortcuts` | Show the keyboard shortcut reference. |
| `secondary-shift-b` | `Workspace && !modal` | `rgitui::SwitchBranch` | Pick a branch or tag to check out. |
| _unbound_ | — | `rgitui::SwitchToPreviousBranch` | Check out the branch HEAD was on before, like `git switch -`. |
| _unbound_ | — | `rgitui::Blame` | Blame the selected file. |
| `secondary-z` | `Workspace && !modal && !TextInput` | `rgitui::Undo` | Undo the last git operation. |
| _unbound_ | — | `rgitui::FileHistory` | Show the commit history of the selected file. |
| _unbound_ | — | `rgitui::Reflog` | Show the reflog. |
| _unbound_ | — | `rgitui::Submodules` | Show the submodule list. |
| _unbound_ | — | `rgitui::WorktreesOverview` | Show every worktree: branch, drift from the trunk, changes, last edit. |
| _unbound_ | — | `rgitui::ReviewChanges` | Review what the checkout in view changed since it forked from the trunk. |
| _unbound_ | — | `rgitui::PruneWorktrees` | Forget the worktrees whose folders are gone. |
| _unbound_ | — | `rgitui::Bisect` | Show the bisect log. |
| _unbound_ | — | `rgitui::BisectStart` | Start a bisect session. |
| _unbound_ | — | `rgitui::BisectGood` | Mark the current bisect commit as good. |
| _unbound_ | — | `rgitui::BisectBad` | Mark the current bisect commit as bad. |
| _unbound_ | — | `rgitui::BisectReset` | End the bisect session and restore HEAD. |
| _unbound_ | — | `rgitui::BisectSkip` | Skip the current bisect commit. |
| `secondary-shift-f` | `Workspace && !modal` | `rgitui::GlobalSearch` | Search the contents of the working tree. |
| `alt-5` | `Workspace && !modal` | `rgitui::ToggleIssues` | Toggle the issues panel. |
| `alt-6` | `Workspace && !modal` | `rgitui::TogglePullRequests` | Toggle the pull requests panel. |
| `alt-7` | `Workspace && !modal` | `rgitui::ToggleBranchHealth` | Toggle the branch health panel. |
| `alt-8` | `Workspace && !modal` | `rgitui::ToggleStashes` | Toggle the stashes panel. |
| _unbound_ | — | `rgitui::StashBranch` | Create a branch from a stash entry. |
| `secondary-shift-t` or `alt-9` | `Workspace` | `rgitui::OpenThemeEditor` | Open the theme editor. |
| `secondary-shift-p` | `Workspace` | `rgitui::CommandPalette` | Toggle the command palette. |
| `ctrl-tab` | `Workspace && !modal` | `rgitui::NextTab` | Activate the next repository tab. |
| `ctrl-shift-tab` | `Workspace && !modal` | `rgitui::PrevTab` | Activate the previous repository tab. |
| `secondary-w` | `Workspace && !modal` | `rgitui::CloseTab` | Close the active repository tab. |
| `alt-1` | `Workspace && !modal` | `rgitui::FocusSidebar` | Move keyboard focus to the sidebar. |
| `alt-2` | `Workspace && !modal` | `rgitui::FocusGraph` | Move keyboard focus to the commit graph. |
| `alt-3` | `Workspace && !modal` | `rgitui::FocusDetailPanel` | Move keyboard focus to the commit detail panel. |
| `alt-4` | `Workspace && !modal` | `rgitui::FocusDiffViewer` | Move keyboard focus to the diff viewer. |
| `tab` | `Workspace && !modal && !TextInput` | `rgitui::FocusNextPanel` | Move keyboard focus to the next panel. |
| `shift-tab` | `Workspace && !modal && !TextInput` | `rgitui::FocusPrevPanel` | Move keyboard focus to the previous panel. |
| `secondary-[` | `Workspace && !modal` | `rgitui::ShrinkDetailPanel` | Narrow the detail panel. |
| `secondary-]` | `Workspace && !modal` | `rgitui::GrowDetailPanel` | Widen the detail panel. |
| `secondary-up` | `Workspace && !modal` | `rgitui::ShrinkDiffViewer` | Shorten the diff viewer. |
| `secondary-down` | `Workspace && !modal` | `rgitui::GrowDiffViewer` | Heighten the diff viewer. |
| _unbound_ | — | `rgitui::OpenKeymap` | Open keymap.json in your editor to rebind shortcuts. |
| `secondary-q` | `Workspace \|\| SettingsWindow` | `rgitui::Quit` | Quit rgitui. |

## Menu

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `escape` | `Workspace \|\| SettingsWindow` | `menu::Cancel` | Dismiss the focused overlay, dialog, search or selection. |
| `enter` or `space` | `Workspace \|\| SettingsWindow` or `List && !TextInput` | `menu::Confirm` | Activate the selected row, or submit the focused dialog. |
| `down` or `j` | `List` or `List && !TextInput` | `menu::SelectNext` | Move the selection down one row. |
| `up` or `k` | `List` or `List && !TextInput` | `menu::SelectPrev` | Move the selection up one row. |
| `home` or `g` | `List` or `List && !TextInput` | `menu::SelectFirst` | Move the selection to the first row. |
| `end` or `shift-g` | `List` or `List && !TextInput` | `menu::SelectLast` | Move the selection to the last row. |

## GraphView

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `down` or `j` | `GraphView && !modal` or `GraphView && !modal && !TextInput` | `graph::GraphSelectNext` | Select the next commit in the graph. |
| `up` or `k` | `GraphView && !modal` or `GraphView && !modal && !TextInput` | `graph::GraphSelectPrev` | Select the previous commit in the graph. |
| `home` or `g` | `GraphView && !modal` or `GraphView && !modal && !TextInput` | `graph::GraphSelectFirst` | Select the newest commit in the graph. |
| `end` or `shift-g` | `GraphView && !modal` or `GraphView && !modal && !TextInput` | `graph::GraphSelectLast` | Select the oldest loaded commit in the graph. |
| `pagedown` | `GraphView && !modal` | `graph::GraphSelectPageDown` | Move down the graph by a screenful of commits. |
| `pageup` | `GraphView && !modal` | `graph::GraphSelectPageUp` | Move up the graph by a screenful of commits. |
| `shift-down` or `shift-j` | `GraphView && !modal && !TextInput` | `graph::GraphExtendSelectionNext` | Add the next commit in the graph to the selection. |
| `shift-up` or `shift-k` | `GraphView && !modal && !TextInput` | `graph::GraphExtendSelectionPrev` | Add the previous commit in the graph to the selection. |
| `s` | `GraphView && !modal && !TextInput` | `graph::SquashSelected` | Squash the selected commits into the oldest of them. |
| `escape` | `GraphView && !modal` | `graph::GraphCancel` | Close the graph search, or dismiss the graph context menu. |
| `y` | `GraphView && !modal && !TextInput` | `graph::CopyCommitSha` | Copy the selected commit's SHA to the clipboard. |
| `shift-c` | `GraphView && !modal && !TextInput` | `graph::CopyCommitMessage` | Copy the selected commit's message to the clipboard. |

## DiffViewer

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `down` or `j` | `DiffViewer && !modal && !TextInput` | `diff::DiffSelectNext` | Move the diff cursor down one row. |
| `up` or `k` | `DiffViewer && !modal && !TextInput` | `diff::DiffSelectPrev` | Move the diff cursor up one row. |
| `home` or `g` | `DiffViewer && !modal && !TextInput` | `diff::DiffSelectFirst` | Move the diff cursor to the first row. |
| `end` or `shift-g` | `DiffViewer && !modal && !TextInput` | `diff::DiffSelectLast` | Move the diff cursor to the last row. |
| `]` | `DiffViewer && !modal && !TextInput` | `diff::NextHunk` | Jump to the next hunk. |
| `[` | `DiffViewer && !modal && !TextInput` | `diff::PrevHunk` | Jump to the previous hunk. |
| `d` | `DiffViewer && !modal && !TextInput` | `diff::ToggleDiffDisplayMode` | Switch the diff between unified and side by side, or return to it from the whole file. |
| `f` | `DiffViewer && !ConflictResolver && !modal && !TextInput` | `diff::DiffToggleFileView` | Switch between the file's changes and the whole file. |
| `m` | `DiffViewer && !ConflictResolver && !modal && !TextInput` | `diff::DiffTogglePreview` | Show a Markdown or SVG file rendered, or as its source. |
| `z` | `DiffViewer && !ConflictResolver && !modal && !TextInput` | `diff::DiffToggleImageZoom` | Switch an image between fitting the pane and its actual size. |
| `b` | `DiffViewer && !ConflictResolver && !modal && !TextInput` | `diff::DiffShowBlame` | Blame the file shown in the diff. |
| `h` | `DiffViewer && !ConflictResolver && !modal && !TextInput` | `diff::DiffShowHistory` | Show the commit history of the file shown in the diff. |
| `p` | `DiffViewer && !modal && !TextInput` | `diff::TogglePartialSelection` | Toggle line-level selection in the diff viewer. |
| `s` or `shift-s` | `DiffViewer && !modal && !TextInput` | `diff::StageSelection` | Stage the hunks or lines under the diff selection. |
| `u` or `shift-u` | `DiffViewer && !modal && !TextInput` | `diff::UnstageSelection` | Unstage the hunks or lines under the diff selection. |
| `x` or `shift-x` | `DiffViewer && !modal && !TextInput` | `diff::DiscardSelection` | Discard the unstaged hunks or lines under the diff selection. |
| `alt-s` | `DiffViewer && !modal && !TextInput` | `diff::StageCurrentHunk` | Stage the hunk under the diff cursor. |
| `alt-u` | `DiffViewer && !modal && !TextInput` | `diff::UnstageCurrentHunk` | Unstage the hunk under the diff cursor. |
| `a` or `shift-a` | `DiffViewer && !modal && !TextInput` | `diff::ApplySelection` | Apply the hunks or lines under the diff selection to the working tree. |
| `r` or `shift-r` | `DiffViewer && !modal && !TextInput` | `diff::RevertSelection` | Revert the hunks or lines under the diff selection in the working tree. |
| `alt-a` | `DiffViewer && !modal && !TextInput` | `diff::ApplyFile` | Apply the whole file to the working tree. |
| `alt-r` | `DiffViewer && !modal && !TextInput` | `diff::RevertFile` | Revert the whole file in the working tree. |
| `secondary-c` | `DiffViewer && !modal && !TextInput` | `diff::CopyDiffSelection` | Copy the selected diff lines to the clipboard. |
| `secondary-a` | `DiffViewer && !modal && !TextInput` | `diff::SelectAllDiffLines` | Select every line in the diff. |
| `escape` | `DiffViewer && !modal && !TextInput` | `diff::DiffClearSelection` | Clear the diff's text selection, then its selected rows. |
| `shift-left` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionLeft` | Extend the diff's text selection one character to the left. |
| `shift-right` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionRight` | Extend the diff's text selection one character to the right. |
| `shift-up` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionUp` | Extend the diff's text selection one line up. |
| `shift-down` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionDown` | Extend the diff's text selection one line down. |
| `secondary-shift-left` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionWordLeft` | Extend the diff's text selection to the start of the word on the left. |
| `secondary-shift-right` | `DiffViewer && !modal && !TextInput` | `diff::DiffExtendSelectionWordRight` | Extend the diff's text selection to the end of the word on the right. |
| _unbound_ | — | `diff::CopyDiffAsPatch` | Copy the selected diff lines as a patch that `git apply` accepts. |
| _unbound_ | — | `diff::CopyDiffNewLines` | Copy only the new side of the selected diff lines. |
| _unbound_ | — | `diff::CopyDiffOldLines` | Copy only the old side of the selected diff lines. |
| _unbound_ | — | `diff::CopyDiffWithLineNumbers` | Copy the selected diff lines with their line numbers. |
| _unbound_ | — | `diff::DiffViewOptions` | Open the diff's View options: wrapping, whitespace, context lines and more. |
| _unbound_ | — | `diff::DiffToggleWrap` | Wrap long lines in the diff, or stop wrapping them. |
| _unbound_ | — | `diff::DiffToggleWhitespace` | Mark whitespace in the diff, or stop marking it. |
| `1` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictUseCurrent` | Put Current into the selected conflict's Result. |
| `3` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictUseIncoming` | Put Incoming into the selected conflict's Result. |
| `b` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictUseBoth` | Put Current followed by Incoming into the selected conflict's Result. |
| `shift-b` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictUseBothReverse` | Put Incoming followed by Current into the selected conflict's Result. |
| `0` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictReset` | Reset the selected conflict to unresolved. |
| `secondary-enter` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictSave` | Save the complete conflict Result and stage the file. |
| `e` | `ConflictResolver && !modal && !TextInput` | `diff::ConflictOpenEditor` | Open the conflicted working file in the configured editor. |

## DetailPanel

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `v` | `DetailPanel && !modal && !TextInput` | `detail::ToggleFileTree` | Switch the changed-files list between the flat and tree layouts. |
| `[` | `DetailPanel && !modal && !TextInput` | `detail::PrevCommitDetails` | Show the previous commit's details. |
| `]` | `DetailPanel && !modal && !TextInput` | `detail::NextCommitDetails` | Show the next commit's details. |
| `/` or `secondary-f` | `DetailPanel && !modal && !TextInput` or `DetailPanel && !modal` | `detail::FileSearch` | Filter the changed-files list. |

## Sidebar

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `s` | `Sidebar && !modal && !TextInput` | `sidebar::ToggleStageRow` | Stage or unstage the selected file. |
| `x` or `delete` | `Sidebar && !modal && !TextInput` or `Sidebar && !modal` | `sidebar::DiscardRow` | Discard the selected change, or delete the selected branch, tag or stash. |
| `/` or `secondary-f` | `Sidebar && !modal && !TextInput` or `Sidebar && !modal` | `sidebar::FilterBranches` | Filter the branch list. |

## BlameView

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `escape` or `d` | `BlameView && !modal` or `BlameView && !modal && !TextInput` | `blame::BlameShowDiff` | Leave the blame view and go back to the diff. |
| `h` | `BlameView && !modal && !TextInput` | `blame::BlameShowHistory` | Show the blamed file's commit history. |

## FileHistoryView

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `escape` or `d` | `FileHistoryView && !modal` or `FileHistoryView && !modal && !TextInput` | `history::HistoryShowDiff` | Leave the file history and go back to the diff. |
| `b` | `FileHistoryView && !modal && !TextInput` | `history::HistoryShowBlame` | Blame the file whose history is shown. |

## ReflogView

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `y` | `ReflogView && !modal && !TextInput` | `reflog::ReflogCopySha` | Copy the selected reflog entry's commit SHA. |
| `c` | `ReflogView && !modal && !TextInput` | `reflog::ReflogCheckout` | Check out the selected reflog entry's commit. |
| `r` | `ReflogView && !modal && !TextInput` | `reflog::ReflogResetSoft` | Reset the current branch to the selected reflog entry, keeping changes staged. |
| `shift-r` | `ReflogView && !modal && !TextInput` | `reflog::ReflogResetHard` | Reset the current branch to the selected reflog entry, discarding changes. |

## InteractiveRebase

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `secondary-up` | `InteractiveRebase` | `rebase::RebaseMoveUp` | Move the selected commit earlier in the rebase plan. |
| `secondary-down` | `InteractiveRebase` | `rebase::RebaseMoveDown` | Move the selected commit later in the rebase plan. |
| `p` | `InteractiveRebase && !TextInput` | `rebase::RebasePick` | Keep the selected commit as it is. |
| `r` | `InteractiveRebase && !TextInput` | `rebase::RebaseReword` | Reword the selected commit's message. |
| `s` | `InteractiveRebase && !TextInput` | `rebase::RebaseSquash` | Squash the selected commit into the previous one. |
| `f` | `InteractiveRebase && !TextInput` | `rebase::RebaseFixup` | Squash the selected commit into the previous one, discarding its message. |
| `d` | `InteractiveRebase && !TextInput` | `rebase::RebaseDrop` | Drop the selected commit. |

## ThemeEditor

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `tab` | `ThemeEditor` | `theme::ThemeEditorNextField` | Focus the next field in the theme editor. |
| `shift-tab` | `ThemeEditor` | `theme::ThemeEditorPrevField` | Focus the previous field in the theme editor. |

## CreatePrDialog

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `shift-enter` | `CreatePrDialog` | `pr::SubmitPullRequest` | Open the pull request described in the dialog. |

## MarkdownText

| Keystroke | Context | Action | Description |
| --- | --- | --- | --- |
| `secondary-c` | `MarkdownText` | `markdown::CopyText` | Copy the selected text of a commit message, pull request or issue. |
| `secondary-a` | `MarkdownText` | `markdown::SelectAllText` | Select all of a commit message, pull request or issue and its comments. |

## Key contexts

A binding fires when its context matches somewhere on the path from the focused element to the window root, and the deepest matching binding wins. That is what lets one keystroke mean different things in different panels without any `if focused` checks.

| Context | Set on |
| --- | --- |
| `Workspace` | the workspace root, so it is always in scope |
| `SettingsWindow` | the settings window root |
| `modal` | added to the workspace root while any overlay or dialog is open |
| `TextInput` | any text field, so single-key shortcuts do not steal typing |
| `List` | every panel, picker and dialog that owns a row selection |
| a view name | the panel, overlay or dialog of that name — see the tables above |

Contexts combine with `&&`, `||` and `!`, and `>` matches a descendant. `!TextInput` is false whenever a text field is anywhere on the focus path, which is why the vim-style letters carry it and the arrow keys do not.

## Where a panel wins a keystroke

The deepest match wins, so a few of the shortcuts above cannot be reached while a particular panel has focus. That is intended — the alternative would be a panel unable to give a letter its own meaning. Both bindings stay active; only one of them is what the keystroke does in that panel.

| Keystroke | Runs | While focused | So this is out of reach |
| --- | --- | --- | --- |
| `/` | `sidebar::FilterBranches` | the sidebar | `rgitui::Search` |
| `secondary-f` | `sidebar::FilterBranches` | the sidebar | `rgitui::Search` |
| `escape` | `graph::GraphCancel` | the commit graph | `menu::Cancel` |
| `/` | `detail::FileSearch` | the commit detail panel | `rgitui::Search` |
| `secondary-f` | `detail::FileSearch` | the commit detail panel | `rgitui::Search` |
| `escape` | `diff::DiffClearSelection` | the diff viewer | `menu::Cancel` |
| `escape` | `blame::BlameShowDiff` | the blame view | `menu::Cancel` |
| `escape` | `history::HistoryShowDiff` | the file history | `menu::Cancel` |
