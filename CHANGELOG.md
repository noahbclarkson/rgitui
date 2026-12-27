## [Unreleased]

Undo you can rely on, staging that does what you clicked, and conflicts
that lead you from one to the next. Checkout, merge, cherry-pick, revert and
abort now go through git itself and leave your other changes alone; several
operations that could lose work no longer do. The graph, diff, blame,
sidebar, home screen, dialogs and settings have all been redrawn to be
easier to read and to use from the keyboard.

> **`Ctrl+Z` is now Undo.** It used to stash your changes. Stash and pop are
> `Ctrl+Alt+S` and `Ctrl+Alt+P`. A binding in your own `keymap.json` still
> wins.

### Added

- **Pending changes list their files in Details.** Selecting *Pending
  changes* in the graph, or a changed file anywhere, shows the checkout's
  files under Conflicts, Staged and Unstaged, with the one in the diff
  marked. Click one, or use the arrow keys, to see its diff.
- **Commit details show a commit's parents.** Click one to go to it. `#123`
  in a commit message links to the issue on GitHub.
- **Undoing a commit gives its message back.** When a commit made from the
  commit panel is undone and the panel is empty, the summary, description
  and co-authors return with the changes.
- **Search options.** Repository search has buttons beside the box to match
  case, match whole words and use a regular expression.
- **Blame shows what each line was about.** Every block has the commit's
  summary and author where there is room, and a bar that is stronger for
  newer changes. The code is coloured as in the diff, and long lines scroll
  sideways while the commit column stays in place. Lines you have changed
  say "Not committed yet".
- **Conflict columns name their branches.** The resolver's headings say
  which branch and commit each side is, and the code has syntax colours with
  the parts that differ marked.
- **File history names a renamed file.** A commit from before a file was
  renamed says what it was called then.
- **Discard a hunk or selected lines.** Hunks of an unstaged diff have a
  *Discard* button beside *Stage*, and `x` in the diff discards the hunks or
  lines selected. It asks first unless confirmations are off, touches only
  that part of the file, and *Undo* brings the changes back.
- **Stage from the diff's right-click menu.** The menu now starts with what
  you can do to the change under the pointer: *Stage Hunk*, *Discard Hunk*,
  or *Stage 3 Lines* when lines are selected. Unstage, apply and revert are
  there for the diffs that offer them.
- **Undo for a discarded file.** Discarding a file in the Unstaged list can
  be undone, including an untracked file it deleted. Files larger than 4 MB
  are discarded without undo.
- **Undo from the toast.** The message that reports a commit, amend,
  cherry-pick, revert, reset, discard, applied hunk, or deleted branch, tag
  or stash now has an *Undo* button and stays for ten seconds.
- **Undo covers more.** Amending a commit, dropping a stash, and soft and
  mixed resets can be undone. The command palette says what *Undo Last
  Operation* would take back, or that there is nothing to undo.
- **Three ways to reset from the graph.** A commit's menu offers *Reset to
  here, keep staged*, *keep unstaged* and *discard changes*. It only had the
  last one, called "Reset to here".
- **Undo for merges.** A finished merge or fast-forward offers *Undo*, like
  a commit, cherry-pick or revert.
- **Stash and switch.** When uncommitted changes stand in the way of a
  checkout, the banner names the files and offers to stash everything and
  switch.
- **The sidebar shows which branches are open in another worktree.**
  Checking one out says where it is open and offers to go there.
- **The commit panel fills in git's message** for a merge, cherry-pick or
  revert that stopped on a conflict, when nothing has been typed.
- **The Create Tag dialog shows the subject of the commit** it will tag.
- **Resolve conflicts from the banner.** While a merge, rebase, cherry-pick
  or revert waits on conflicts, *Resolve conflicts* opens the first file
  that has them, and *Continue* becomes the main button once none are left.
- **Simplified Chinese is complete.** Every string is translated, and texts
  whose English had changed were translated again.
- A pull into diverged history says how far apart the two sides are and
  offers **Merge** and **Rebase**, instead of showing git's advice. A new
  setting, *Pull When Branches Have Diverged*, makes the choice for every
  pull; by default Git config decides.
- A push refused because the remote has newer commits offers **Pull** in its
  banner.
- **Skip** for a paused rebase, and for a cherry-pick or revert of several
  commits: it leaves the commit out and carries on with the rest.
- The push button says where the push goes, and reads **Publish** when the
  branch has no upstream yet or tracks a branch of another name. Force Push
  names the branch it will replace.
- **Bisect from the banner.** While a bisect runs, *Good*, *Bad*, *Skip* and
  *End bisect* are on the banner. When the first bad commit is found, the
  banner and the Bisect view name it, with *Show in graph*.
- **Update all submodules.** The Submodules view has *Update all*, which
  clones missing submodules and checks out the recorded commits.
- The graph's right-click menu follows the commit. A branch on it is offered
  by name, to check out or to merge into the branch you are on; resets say
  which branch moves; *Interactive rebase from here…* starts a rebase; and
  what could not work on that commit is left out, such as *View on GitHub*
  without a GitHub remote.
- **Change the message of an unpushed commit.** The graph's right-click
  menu offers *Change commit message* for commits that no remote-tracking
  branch reaches. The latest commit leaves staged and unstaged changes
  where they are; an earlier one rewrites it and the commits after it on
  the current branch.
- Searching the graph finds a commit by its hash, short or full.
- Page Up and Page Down move through the graph by a screenful.
- Double-click a column edge in the graph's header to give the column its
  default width back.
- Right-click menus for changed files, folders, tags, remotes and remote
  branches in the sidebar. A file's menu opens its history or blame, your
  editor or its folder, copies its path, and adds an untracked file to
  `.gitignore`.
- Stage, unstage or discard a whole folder from its row in the sidebar.
  Discarding asks first and says how many files would be deleted.
- A Conflicts section in the sidebar, above Staged, while files have
  conflicts.
- A new-branch button on the Branches header.
- Branch Health can check out and delete branches, shows a branch in the
  graph when you click it, and has a Merged filter.
- The worktrees overview, Branch Health and Stashes panels work from the
  keyboard: arrow keys to move, Enter to open.
- **Cancel a fetch, pull or push.** The cancel button now stops network
  operations too, along with everything git started for them.
- **Repository tab menu.** Right-click a tab to close it, close the others,
  copy its path or show it in the file manager.
- **Type a path where there is no folder dialog.** On a system without one,
  *Open Folder*, *Clone* and *New Repository* ask for the path instead of
  doing nothing. `~` works.
- **New branch: switch to it once created.** The dialog also names the
  branch or commit the new one starts from.
- Repository tabs scroll sideways when there are more than fit, with the
  open one kept in view, and a middle click closes a tab.
- When a repository of a workspace cannot be opened, a message says which
  one and offers to remove it from the workspace.
- **Pull requests from a fork.** With an `upstream` remote, the *Issues* and
  *PRs* panels show the upstream project first, and a list above them
  switches between the repository's GitHub remotes. *New Pull Request* opens
  against the repository shown, with your branch named by its owner.
- **Push and create.** *New Pull Request* says when the branch is not on
  GitHub, or has commits that are not, and pushes it before creating the
  pull request.
- *New Pull Request* has a list to pick the base branch from, in place of
  always using the default branch.
- **Sign in to GitHub** from the *Issues* and *PRs* panels when a repository
  needs it.
- Claude Haiku 5.5, Sonnet 5.6 and Opus 5.6 are in the list of Anthropic
  models.
- **Menus work from the keyboard.** Up, Down, Home, End, Enter and Escape
  work in every right-click menu, and a menu taller than the window scrolls.
- **Text fields have a right-click menu** with Undo, Cut, Copy, Paste and
  Select All. On Linux, selected text can be pasted with the middle mouse
  button.
- **Theme, accent and language choices work from the keyboard.** Tab reaches
  each list, and the arrow keys choose.

### Changed

- **rgitui opens on something.** The pending changes and the first file's
  diff are shown at once, or the latest commit when there are none.
- **Commit details start with the title.** Who, when and the hash share one
  line under it; the email and the full date are in its tooltips. A commit
  with many tags or branches shows six and a *+N more* button, so the
  message stays in view, and a long file name is cut in the middle.
- **The commit button says what it will do.** It spans the panel, reads
  *Commit merge* during a merge, and its tooltip gives the reason when it
  cannot be used. *Continue* in the merge banner commits with the same
  message.
- **Staging a file opens the next one.** When the file on screen has nothing
  left to stage or unstage, the next file in the list opens, and the pane
  says so when none is left. *Save & Stage* in the conflict resolver goes on
  to the next conflicted file in the same way.
- **The conflict resolver goes to the conflicts.** It opens at the first
  one, has buttons for the previous and next, and moves on once you choose a
  side. *Save & Stage* is the main button; the less common actions are in
  the "…" menu.
- **The diff header stays put.** *Unified*, *Split* and *File* are one
  switch in the same place for every file, apart from the *Lines* and *View*
  buttons.
- **Split view wraps long lines**, so a change at the end of a line is no
  longer off the edge. *Wrap Long Lines Side by Side* in Settings turns it
  off.
- **Search runs as you type** and ignores case unless you type a capital
  letter. It looks for the text as written unless regular expressions are
  on, and finds text in new files that are not tracked yet.
- **Lines mode stays on** from one file to the next.
- A commit's diff says which commit it is from, and a change to a file's
  mode says what it changed from and to.
- **Hunk buttons say what they act on.** With lines selected in line mode,
  the button on their hunk reads *Stage 3 Lines* and stages those lines
  rather than the whole hunk.
- **Discarding an untracked file says that it deletes it**, in the title,
  text and button of the confirmation.
- **`Ctrl+Z` is Undo.** It stashed your changes before. Stash and pop are
  now `Ctrl+Alt+S` and `Ctrl+Alt+P`. A binding in your own keymap still
  wins.
- **Undo works for ten minutes** rather than one, now that it checks the
  repository is still as the operation left it.
- **Confirmations say what is at stake.** Force push names the branch and
  remote it overwrites and is marked as destructive. Discard All and Clean
  Untracked count the files, dropping a stash shows its message, and
  deleting a branch says which branch holds its commits or that none does.
- **Drop Stash in the command palette asks first**, and Clean Untracked is
  unavailable when there is nothing to clean.
- **Checkout, merge, cherry-pick and revert keep uncommitted changes**, as
  git does, and refuse only when they would overwrite a file.
- **Cherry-pick and revert commit right away**, with the original message
  (and, for a cherry-pick, the original author), instead of leaving the
  changes staged. Merge commits are applied against their first parent.
- **Merges follow `merge.ff`**, and their message says which branch they
  went into.
- **Commit messages are tidied as git tidies them**: trailing spaces and
  extra blank lines are removed.
- Banners are tinted clearly in light themes, where they had turned a muddy
  grey, and share one look. The *Inspecting worktree* banner no longer looks
  like a warning.
- Clicking anywhere on the commit panel's title collapses or expands it.
- A plain rebase says *Rebasing*, without *(interactive)*.
- Force push also refuses to replace commits that were fetched in the
  background but never merged (`--force-if-includes`, with Git 2.30 or
  newer).
- Push All and Pull All ask first, naming each repository and its branch.
- Interactive rebase and squash act on the worktree being inspected, like
  commit, push and reset.
- A failed operation's banner stays with its repository: it shows only in
  that repository's tab, Retry runs there, and closing the tab removes it.
- Branches and tags are sorted by number, so `feature/api-2` comes before
  `feature/api-14`. Tags are listed newest version first.
- *Mark as good* and *Mark as bad* are in the graph's menu only while a
  bisect is in progress.
- Fetch, Pull and Push are disabled in a repository without a remote, and
  Branch in one without commits. Their tooltips say why.
- Bisect, submodules and the code search work on the worktree you are
  inspecting.
- The commit graph is easier to read. Avatars wear a ring in their line's
  colour, HEAD has a halo, merges are small nodes with a quieter subject,
  and pending changes are a dashed ring with a pencil. Other worktrees' rows
  are no longer tinted across the graph, and name their worktree in its
  line's colour.
- Lines that join from several lanes away cross level with the commit
  instead of sloping over the lanes between.
- Subjects have more room: the strip that was kept empty under the header's
  buttons is gone. A subject that is cut off shows in full on hover.
- Search marks the text that matched, and stays on its match when the
  history refreshes. While older history is being searched it says so rather
  than *No matches*.
- What the graph shows, chosen in its *Display Settings* menu, is kept
  between sessions.
- Older history loads as you scroll towards the end of the list.
- The handle to drag a commit onto another for a rebase shows on the row
  under the pointer.
- *Copy date* copies the time with its time zone.
- The sidebar marks one row at a time: the branch, tag, stash or file the
  window is showing. The worktree in view has a check mark, like the current
  branch.
- An active branch filter is spelled out under the header with a button to
  clear it, Escape clears it too, and the current branch stays listed
  whatever the filter.
- Stashes are named by their message, with their age beside them, and Apply
  and Pop are in words.
- The Staged and Unstaged headers are quieter: hover the count for the
  number of files of each kind.
- The worktrees overview shows its actions only on the row under the
  pointer, drops the less important columns when it is narrow, and shows
  State only while an operation is in progress.
- Branch Health no longer calls the main branch merged or stale.
- **New home screen layout.** Open, clone and create sit beside the filter,
  each repository shows its branch, changes and last commit on two lines,
  and workspaces are cards. A workspace that only holds one repository and
  was never named is no longer listed. The first run has its own page.
- **Settings are easier to read.** Each control sits beside the text it
  belongs to, related settings share a card, every number has the same
  stepper, and clicking anywhere on an on/off setting toggles it. The window
  follows the interface font size. In *Auto*, each theme list says when it
  is used.
- **Creating a worktree** suggests a folder, says which branch it will check
  out or create, stays open while git works, and shows a failure in the
  dialog.
- **Reset confirmations** name the branch, the commit and the worktree they
  act on.
- **Interactive rebase** picks an action from a menu that says what each one
  does, instead of cycling through them on click.
- **The toolbar and the right panel tabs** drop labels before they run out
  of room, and never cut off a button.
- The outcome of an operation shows in one place. A failure in the
  repository on screen is a banner with the reason and what to do about it,
  with the rest of git's output behind *Show details*; a file that could not
  be staged, unstaged or discarded is a toast. A success is a toast only,
  with *Details* when git printed more than a line. Git's hints and progress
  lines are left out.
- A failure in a repository that is not on screen names the repository and
  has a *Show* button.
- A command about the repository, run from the home screen, goes back to
  that repository first.
- The command palette opens above a dialog, and closing it returns the
  keyboard to that dialog.
- What you typed in *New Pull Request* is kept for the branch when the
  dialog closes, and a failure reported after closing it shows as a message.
- *Comment* and *Request Changes* on a pull request wait for a comment,
  which GitHub requires.
- An AI message that ran into the model's output limit says that its end is
  missing.
- The AI temperature is left out for the Claude and OpenAI models that do
  not accept one, and models that reason before they answer get room to do
  so.
- **Muted text, badges and status colours are easier to read.** They were
  too faint in many built-in themes, above all on selected rows, chips and
  dialogs.
- **Every dialog has a close button**, and its icon lines up with the title.
- **Saving a theme under the name of another theme you made asks first.**

### Fixed

- **Commit messages no longer get lost.** Each worktree keeps its own draft,
  and the message, co-authors and options stay in the panel until the commit
  is made, so a failed hook costs nothing.
- **Amend replaces only the commit you chose to amend.** If the branch moved
  after *Amend* was ticked, nothing is changed and rgitui says so.
- **Co-authors join the trailers of a message** instead of starting a second
  block that git does not read.
- **Commit messages show as they were written.** `<tags>`, `snake_case`
  names, `*.globs` and trailers were dropped or restyled as Markdown.
- **The graph, sidebar, details and diff agree on what is selected.** A
  selection on the latest commit follows a commit, an amend or a checkout,
  details show current branch badges, and a row that appears in the graph no
  longer moves the selection onto another commit.
- **Details open at the top** for each commit instead of where the last one
  was scrolled to.
- **Ctrl+Z after committing undoes the commit.** The keys went into the
  commit panel's folded-away summary field.
- **A refresh no longer closes the file you are looking at.** Images, binary
  files, files whose mode alone changed, and files opened from a search went
  blank whenever anything in the repository changed.
- **A commit opened from file history or blame shows that file.** It showed
  whichever file came first in the commit.
- **Conflict choices are kept when you look at another file.** Coming back
  to the file used to start it over.
- **Search no longer says there are no matches while you are typing**, or
  for the text you searched before.
- Opening a search result no longer covers the code with a notification, and
  a file with no changes is no longer labelled "Unstaged".
- Escape closes the diff header's menus, and the arrow keys and Enter work
  in them.
- Notes on a changed line ending or a cut-short line no longer sit in front
  of the code.
- Only what changed is marked in a line: changing a number no longer marks
  the bracket and semicolon after it, and a line that was replaced
  altogether is not marked word by word.
- Added and removed lines are coloured to the edge of the pane.
- The buttons on a hunk no longer spill out of their row when the interface
  font is larger than the code font.
- **Stage and Unstage always act on the hunk you clicked.** Pressing Stage
  on one hunk and then quickly on the next staged the first and the third,
  since the second click was counted against a diff that had already
  changed. What you see is now what is staged, and if that part of the file
  has changed on disk in the meantime, nothing is done and rgitui says so.
- **Staging some lines of a changed block works.** Selecting part of a
  replaced block failed or put lines in the wrong order.
- **Staging several hunks at once stages all of them.** Only the first one
  was staged and the others failed because the index was locked.
- **Staging a deletion from the diff stages the deletion**, not an empty
  file, and unstaging a newly added file makes it untracked again instead of
  leaving an empty one staged.
- **Partial staging keeps a file's bytes.** Files that are not UTF-8, have
  Windows line endings or do not end in a newline are staged as they are,
  and lines of a file git does not track yet can be staged on their own.
- **Partial staging follows the diff options.** Hunks are staged as shown
  whatever the diff algorithm and number of context lines, and applying or
  reverting hunks of a commit follows them too.
- **Staged files can be viewed before the first commit.** The diff of a
  staged file failed to open in a repository without commits.
- **Discard on an Unstaged row no longer touches what is staged.** It put
  the file back to HEAD, losing its staged hunks, and deleted a newly added
  file from disk. It now goes back to the staged version, as `git restore`
  does.
- **File names with brackets are taken literally.** Discarding or unstaging
  `[id].tsx` also discarded or unstaged `i.tsx` and `d.tsx`, and its history
  listed their commits.
- **Unstage All keeps a merge, rebase, cherry-pick or bisect in progress.**
  It deleted their state, so a rebase could be neither continued nor
  aborted. Files with unresolved conflicts are left as they are.
- **Clean Untracked no longer deletes repositories and worktrees inside the
  repository.**
- **Discard no longer deletes a repository inside the working tree**, or a
  folder that has taken a file's place. It explains why instead.
- **Git LFS and other filters are applied when staging and discarding.** The
  whole asset was staged instead of its LFS pointer, and discarding wrote
  the pointer to disk. Files with a `working-tree-encoding` are handled too.
- **Files with a filter are no longer listed as changed** when git finds
  them unchanged.
- **Unstage All and Discard work before the first commit.**
- **Staging a changed symbolic link whose target is missing stages the
  link**, not its deletion, and discarding an untracked one deletes it.
- **Error messages no longer end in libgit2's codes** (`class=Reference (4);
  code=NotFound (-3)`).
- **Undo no longer destroys or misplaces work.** It was recorded before the
  operation had finished, so undoing one that failed reset the branch
  anyway; it hard-reset over edits made since; and it did not notice that
  the branch had moved on. Undo is now offered only for what succeeded, goes
  back only from the commit the operation made, keeps unrelated edits, and
  refuses with a reason when something is in the way.
- **Undoing a merge commit puts the merge back in progress**, so committing
  again still makes a merge.
- **A stash that conflicts is kept.** Popping one could remove it from the
  list, or report success, with the conflicts still unresolved.
- **The stash you pick is the stash you get.** Stashes were remembered by
  their position, so one made or dropped elsewhere in the meantime had a
  different stash popped or deleted.
- **A hard reset with uncommitted changes can be undone in full.** The
  changes it discarded come back with the commits.
- **Resetting no longer ends a rebase or bisect in progress**, and stash and
  reset respect Git LFS and other filters.
- **Restored branches and tags are what they were.** A branch gets its
  upstream back, and an annotated tag is the same tag object.
- **Aborting keeps unrelated uncommitted changes.** Aborting a merge,
  cherry-pick or revert reset every file to HEAD. Aborting a bisect returns
  to the branch it started from.
- **Checkout, merge, new branch, new tag and reflog act on the worktree in
  view** instead of always on the main checkout, and the sidebar ticks that
  worktree's branch.
- **Checking out a branch that is open in another worktree changes
  nothing.** It used to replace the files before failing.
- **Amend is unavailable while a merge, cherry-pick, revert or rebase is
  stopped.** It folded the resolution into the previous commit.
- **Committing a stopped cherry-pick or revert finishes it**, keeps the
  original author, and carries on with any commits still to come.
- **Conflict comments no longer end up in merge commit messages.**
- **A failed checkout of a remote branch leaves no local branch behind**,
  remotes with a slash in their name work, and a branch that already tracks
  it is switched to.
- **Deleting the last tracked file can be committed**, and a commit with no
  changes or a blank message is refused.
- **Merging into a detached HEAD fast-forwards** when it can.
- **Double-clicking the current branch no longer reports a failure.**
- **A failed hook is named.** The banner says which hook stopped the commit,
  with all of its output under *Show details*, instead of showing the first
  line the hook printed.
- Messages about applying, reverting and resolving changes, refused keys in
  the diff, failed loads, squashing, `keymap.json` problems and the
  auto-fetch interval follow the chosen language.
- On Windows, applying, reverting or staging part of a file no longer
  flashes a console window.
- Pushing a branch started from another one, such as a topic branch created
  from `origin/main`, no longer pushes its commits to that other branch. It
  is published under its own name; `push.default = upstream`,
  `branch.<name>.pushRemote` and `remote.pushDefault` are followed.
- A branch that tracks a local branch with a slash in its name can be
  fetched, pulled and pushed. The part before the slash was taken for a
  remote.
- Pushing to a second remote no longer changes the branch's upstream.
- Saved tokens are only given to the exact host they are for, and only over
  HTTPS. A submodule, redirect or LFS server on another host could ask for
  them before.
- `core.sshCommand` and `GIT_SSH_COMMAND` are respected when no SSH key is
  chosen in Settings.
- Rewording a commit in an interactive rebase keeps its body and trailers,
  and starting to reword a second commit keeps what was typed for the first.
- An interactive rebase whose oldest commit is set to Squash or Fixup is
  explained in the dialog instead of starting a rebase that could not
  continue.
- Interactive rebase leaves no folders behind in the temporary directory.
- When an SSH fetch or push is refused and the HTTPS attempt fails too, the
  SSH error is shown rather than the second one.
- Credentials for a push are looked up for the remote's push URL when it has
  one.
- A remote's tooltip no longer shows a user name or password embedded in its
  URL.
- One unreadable branch, such as a `main 2` file left by a sync tool, no
  longer empties the whole window.
- A repository that cannot be read says why, and a refresh that keeps
  failing is reported instead of leaving old data on screen.
- Initializing a submodule now clones it. It used to leave the folder empty.
- Commits made on a detached worktree appear in the graph, and worktrees
  added or deleted outside the app are noticed.
- Changes missed by the file watcher are picked up when you come back to the
  window, and you are told if watching fails.
- Turning on *Only your commits*, or loading more history, during a fetch no
  longer gets undone when the fetch ends.
- A manual refresh can no longer put older data over the result of a newer
  operation.
- Ahead and behind counts and merged marks show on branches right after a
  repository is opened and after every operation.
- The Reflog, Bisect and Submodules views update while they are open.
- Code search works with `color.ui=always` and `grep.column` in your Git
  configuration.
- A new repository shows its branch instead of "detached", and says how to
  make the first commit.
- The home screen reads your recent repositories again each time it opens.
- A commit made or fetched while the graph's right-click menu was open moved
  the menu to another commit, so *Reset to here* could reset to the wrong
  one.
- The author and date columns could not be sized by dragging: the edge ran
  away from the pointer.
- Going to a commit further back than the loaded history loaded one page and
  stopped. It now loads until the commit is found, says so while it does and
  can be stopped, and says when no branch or tag leads to the commit.
- The graph stays where it was scrolled to when commits or worktrees appear
  above.
- Leaving a worktree cleared the details of the commit that was still
  selected, or left nothing selected at all.
- The filters in the branch pickers list only the kinds of ref the picker
  offers.
- The keyboard cursor in the sidebar could move out of view when the
  sections did not all fit.
- Lists in the sidebar ended in the middle of a row.
- In the worktrees overview, the Remove button was cut off, the last commit
  could be missing, and the headers did not line up with their columns.
- The reflog could show two selected rows.
- The command palette puts the command you typed first: "push" is Push,
  "sta" is Stash, and "hard reset" finds Reset Hard. A command that cannot
  run right now is still listed, with the reason.
- The code font list starts with fixed-width fonts.
- *Stash* on a checkout without changes says so instead of opening a dialog
  that could only fail.
- A worktree name with a slash, or a folder whose parent does not exist yet,
  no longer fails.
- A long message in Settings no longer squeezes the page description.
- Closing a repository's tab let go of nothing: the repository stayed open,
  watched and refreshed until rgitui quit.
- A revert, cherry-pick, merge, pull or rebase that stops on conflicts is no
  longer reported as a failure; the banner with *Continue* and *Abort* is
  the only one shown.
- What was said about a failed operation goes once the operation is over,
  however it was concluded, and the status bar shows its error icon only
  beside an error.
- Shortcuts stopped working when an empty view (details, blame, file
  history, reflog, submodules, bisect, or a repository without commits) had
  focus, and moving focus to the right column did nothing while it showed
  issues, pull requests, branch health or stashes.
- Closing a tab in the background no longer brings another one forward.
- A repository that was missing when its workspace opened, such as one on a
  drive that was not connected, was dropped from the workspace for good. It
  now stays, and the tab that was in front is found by its repository.
- The tab in front is remembered when rgitui closes unexpectedly.
- Dialogs opened from the home screen were not drawn until it was left.
- The stash dialog stashes in the repository it was opened for, and creating
  a pull request refreshes the list it was opened from, even when another
  tab is in front by then.
- Opening issues, pull requests, branch health or stashes from the keyboard
  shows the right column if it is hidden, and *Search* in the toolbar shows
  the commit graph if it is hidden.
- Commands in the palette are offered for the worktree being looked at, not
  for the main checkout.
- A repository that cannot be opened at startup says so on screen instead of
  only in the log.
- The new-pull-request button in the *PRs* panel crashed the app.
- Commit messages and pull request drafts failed on every request with newer
  Claude models and OpenAI's reasoning models. A model that refuses a
  parameter is asked again without it.
- A review comment was lost when leaving the pull request, and a review
  still being sent could clear the comment written on another one.
- *Create PR* did nothing on a detached HEAD or without a GitHub remote. It
  says what is missing.
- A pull request GitHub refuses shows GitHub's reason, such as "No commits
  between main and topic", instead of "Validation Failed".
- Requests to GitHub give up after 30 seconds instead of waiting for ever,
  and signing in survives a dropped connection.
- Asking for an AI message while one is being written elsewhere says so, and
  a staged change that cannot be read is reported instead of being described
  from nothing.
- A branch's pull request is matched by the repository it comes from, so
  someone else's `main` is not taken for yours.
- Errors from GitHub are translated.
- **One bad value in `settings.json` no longer resets every setting.** Only
  that value goes back to its default, and a message names it. A damaged
  file is kept beside the new one instead of being overwritten.
- **Two rgitui windows started separately no longer undo each other's
  settings**, and settings from a newer version are kept.
- **Settings are saved on computers without a system keyring.** Typing an AI
  key there stopped every other setting from saving. The key field now says
  that the key could not be stored.
- **Keys and tokens are no longer lost when the keyring refuses them.**
  Those from older versions stay in `settings.json` until they have moved,
  and signing out no longer claims success when the token is still stored.
- **The theme editor scrolls.** Most colours could not be reached in a
  normal window, and fields were drawn over the buttons.
- **Saving a theme no longer overwrites another with a similar name**, such
  as "My Night" and "My-Night!".
- **Escape in a dropdown closes the dropdown**, not the Settings window, and
  the list lines up with its field.
- **Checkboxes keep their size** in narrow panels and with large fonts.
- **Tooltips no longer cover the menu or dialog you just opened.**
- **Lowering *Max Recent Repositories* shortens the list at once.**
- **Worktrees on old commits no longer look broken in the graph.** A
  worktree with uncommitted changes whose commit is further back than the
  loaded history was drawn at the top of the graph with no line, and each
  one took a lane of its own, so several stale worktrees made a staircase
  that widened the graph. They now share one lane, trail a short fading
  line, and show the hash of the commit they are on with a "commit not
  loaded" note. Click the note to load history down to that commit, where
  the row joins it properly.
- **A finished bisect is recognised with current versions of git.** They
  write the result differently, so rgitui went on asking for more marks.
- **A file that took a folder's place can be unstaged**, and its diff no
  longer mixes in what was in the folder.
- **A repository opened through a symbolic link is recognised as the one it
  is.** Reopening a workspace brings the right tab to the front, and opening
  the repository again no longer adds a second tab.
- **The window buttons on Linux are centred.** The minimise, maximise and close
  icons sat at the top of their buttons.

### Security

- **Author email addresses are no longer sent to GitHub's search.** Avatars
  come from GitHub for its no-reply addresses, and from Gravatar, asked with a
  hash, for the others. Some authors show their initials again as a result.
  *Fetch Avatars* in Settings turns every one of these requests off.
- **Images in pull requests, issues and comments load by themselves only when
  GitHub hosts them.** One on another site shows a button that loads it, so a
  comment can no longer record who reads it. *Load Images From Other Sites* in
  Settings brings the old behaviour back.
- **Links in Markdown open only web and mail addresses.** A comment can no
  longer link to a local file or into another app.
- **The AI is shown fewer secrets.** Conflicted files, merges and renamed files
  are filtered like any other diff, so a renamed `.env` is no longer sent under
  its new name. Files named by git object are refused, and a `README.md` or
  `CLAUDE.md` that is really a link to `.env`, `.git/config` or an ignored file
  is not read. More kinds of credential files are known.
- **An AI key never follows a redirect** to another address. The error says to
  enter the final address in Settings.
- **A saved token goes only to the host it belongs to.** Remote addresses are
  parsed strictly. A remote on plain `http://` is not offered one, and the
  message now says that instead of claiming there is no saved sign-in.
- **Settings and caches are written so that only you can read them.** Logs and
  messages leave out email addresses and the credentials in a clone address.
- **Release builds use pinned actions and tools**, and only the job that
  publishes a release may write to the repository.

### Internal

- **GPUI comes from its own repository, at v0.3.0,** in place of a commit of
  Zed's. Curves in the graph no longer need a separate full-window pass.
- The app exits with an error that says why when its window cannot open.

## [0.6.1] - 2026-12-12

Diffs gain text selection and view options, the interface gets new fonts,
seventeen more themes and a scrollbar wherever something scrolls, and the
home screen, workspaces and worktrees show more of what is going on. Large
repositories and many worktrees cost less: refreshes read only the checkout
that changed, history and pull requests appear at once from disk, and less
is held in memory. Auto-fetch works, sparse checkouts no longer show every
left-out file as deleted, and commits no longer carry a stranger's avatar.

> **Commits behave as git's do.** Commit hooks (`pre-commit`, `commit-msg`
> and the rest) now run, so a repository with a slow or failing hook will
> show it; tick *Skip hooks*, beside *Amend* in the commit panel, to commit
> without them. Commits are signed whenever your git configuration says to
> (`commit.gpgsign`), and amending keeps the commit's original author.

### Added

- **Resize the changed-files list.** Drag the top edge of the "files
  changed" bar in the commit details to give the message or the file list
  more room; double-click it to go back to the automatic split. Neither side
  can be dragged out of sight, and the split is kept with the other panel
  sizes.
- **A scrollbar wherever something scrolls.** Only the diff and a few
  sidebar lists had one. The commit list, the Settings pages, dialogs, the
  command palette, pickers and menus, the commit details and the commit
  form, issues and pull requests, blame, file history, the reflog, search
  results, stashes, branch health and submodules now show a scrollbar while
  they hold more than fits. Drag it, or click its track to jump there. It is
  drawn over the edge of the content, so nothing shifts when it appears. In
  the sidebar, Remotes, Stashes, Worktrees and the Staged and Unstaged file
  lists get the scrollbar the branch lists have, and the sidebar itself gets
  one when its sections no longer fit the window. (#113, closes #111)
- **Auto-fetch works.** The auto-fetch interval in Settings was saved and
  never used. With an interval set, rgitui now fetches the repository in
  front on that interval, quietly: no toast when it succeeds, one when it
  starts failing, and it stops asking a remote that refuses your credentials
  until a fetch, pull or push of yours succeeds.
- **Select text in a diff.** Drag over code to select characters,
  double-click a word, triple-click a line, shift-click to extend. The line
  numbers and the `+`/`-` column still select whole rows for staging, and
  the staging keys act on the lines a text selection covers. Right-click for
  *Copy*, *Copy as Patch*, *Copy New Lines Only*, *Copy Old Lines Only* and
  *Copy with Line Numbers*.
- **Diff view options.** A *View* menu in the diff header, and an *Editor &
  Diff* page in Settings: wrap lines, show whitespace, ignore whitespace,
  context lines, word or character diff, tab width, the diff algorithm, and
  line numbers. Syntax colours now follow the theme, with named alternatives
  to choose from.
- **More languages highlighted properly.** TypeScript and TSX, TOML, Kotlin,
  Swift, Dart, Zig, Protobuf, Terraform, GraphQL, Dockerfile, Vue, Svelte and
  Nix have grammars of their own instead of borrowing another language's.
- **Seventeen more themes**, among them Tokyo Night, Nord, Gruvbox,
  Solarized, Rosé Pine, GitHub Light, One Light and a neutral Graphite pair.
  *Auto* follows the system between a light and a dark theme of your choice,
  an accent colour can be set over any theme, and *Import Theme…* reads a Zed
  theme file.
- **Fonts.** The interface is set in IBM Plex Sans, with code, hashes and
  diffs in a separate code font. Both families and sizes are settings, as are
  code ligatures.
- **A home screen that shows your repositories.** Recent repositories with
  their branch, uncommitted changes, ahead and behind, and last commit; a
  filter you can type into; workspaces beside them. Ctrl+H shows it over your
  tabs and Escape takes you back to them.
- **Workspaces you can manage.** Switch with Ctrl+Shift+O or from the title
  bar, and rename, duplicate, pin or delete a workspace. Switching back to a
  workspace you just left is immediate.
- **Hide what you are not using.** Toggle the sidebar and the right panel,
  or enter focus mode for the diff alone. The window reopens where and how
  you left it.
- **See what is happening in each worktree.** Worktree rows show their
  branch, changed files and when they were last edited. A *Worktrees* tab
  lists every worktree with how far it is from the main branch, its changes
  and its last commit, and marks the ones that changed since you last looked.
  *Review changes* shows everything a worktree or branch has that the main
  branch does not, uncommitted work included. Committed changes can be
  applied to or reverted in your working tree a hunk at a time; a review
  that includes uncommitted work is for reading. A worktree whose folder is gone
  is marked, with *Prune* beside it, and a worktree can be removed together
  with its branch.
- **Commits written with an AI agent are marked** in the graph, from their
  author and `Co-authored-by` lines, and a header button shows all commits,
  only those, or only the rest.
- **Commit hooks run.** `pre-commit`, `prepare-commit-msg`, `commit-msg` and
  `post-commit` were skipped. They now run as git would run them, a hook that
  refuses a commit shows its output, a slow one can be cancelled from the
  status bar, and *Skip hooks* is there when you need it.
- **Accounts.** The Auth page is now *Accounts*: who each account is signed
  in as, its token's scopes and expiry, and whether GitHub accepted it. New
  sections set your git name and email, choose how commits are signed (off,
  as git is configured, GPG or SSH, with a test button), and list your SSH
  keys.
- **Sign in from a failed push.** A push, pull or fetch that fails for
  authentication says why in a sentence and offers *Sign in to* the host,
  then retries.
- **More from AI commit messages.** Language, emoji, body length, subject
  length, your own instructions, and recent commits as style examples;
  *Suggest 3* for alternatives; a *Local / custom endpoint* provider for
  Ollama, LM Studio and llama.cpp; and *Draft with AI* in the pull request
  dialog.
- **A branch picker.** *Switch Branch*, *Merge Branch* and *Delete Branch*
  in the command palette, and the branch in the title bar, open a searchable
  list of branches and tags.
- **Small additions.** *Include untracked files* when stashing; file history
  follows renames; a pull request's number on its branch, and *View PR* in
  the toolbar when the current branch has one; the pull request description
  starts from the repository's template.

### Changed

- **A file with one enormous line stays usable.** A minified bundle or a
  one-line JSON file made the diff slow to open and slow to scroll, because
  the whole line was highlighted, compared word by word and drawn on every
  frame. A line longer than 4,000 bytes is now shown up to there, with how
  much more there is and a *Show full line* control that lays the rest out in
  pieces. Copying such a line still copies all of it, and staging is
  unaffected.
- **The window opens filled in.** At launch the window could appear as an
  empty frame with the desktop showing through for a moment, while every
  repository was opened before anything was drawn. The splash is now drawn
  first and the repositories are opened after it.
- **Reopening a repository shows its history at once.** The commit list is
  saved in full rather than its first hundred commits, so the graph no longer
  appears short and then grows.
- **Many worktrees cost what one does.** Saving a file used to read the
  status of every linked worktree and reread every branch, tag and stash. It
  now reads the status of the checkout that changed and nothing else, waits
  between refreshes in proportion to how long the last one took, and leaves a
  tab that is not in front alone until you switch to it.
- **Operations finish sooner and keep your place.** After a commit, checkout,
  fetch, pull or push, history you had scrolled further into is kept, and so
  is the *My Commits* filter. Opening another repository no longer refreshes
  every tab that was already open.
- **Pull requests and issues appear immediately.** Their lists are kept on
  disk and shown at once, then checked against GitHub. They are fetched when
  you open their panel rather than in the background for every tab, which
  used up GitHub's request allowance without a token within half an hour.
  Closed and All show the first page with *Load more*, and the pages loaded
  that way are checked again whenever the first one changes.
- **Avatars are kept between launches**, downloaded once each rather than
  twice, and a handful at a time rather than all at once.
- **Less memory.** Prepared diffs are held within a fixed budget rather than
  a number of entries, a line's highlighting is shared between the unified
  and split views, a tab that is not in front lets go of what it can rebuild,
  and images in rendered Markdown are released when it is closed.
- **Searching file contents stops at 5,000 matches** and says so, rather
  than reading every match of a very common string into memory. A file lists
  its first 200 matches, and the summary counts the files that have more.
- **Force push uses `--force-with-lease`**, so it no longer overwrites work
  pushed by someone else since your last fetch.
- **Amending keeps the commit's author**, as git does. It used to replace
  the author with you.
- **Credentials are sent only where they belong.** A token saved for one
  host is no longer offered to its parent domain, or to any host without an
  account of its own.
- **AI is told less.** Files that look like secrets are withheld from the
  prompt, lockfiles and generated files are summarised, and what the model
  sends back is cleaned of code fences and preambles before it reaches the
  summary field. A saved key reads *Key saved* until it has been verified.
- **The interface says things once.** The tab bar is hidden with one tab,
  the sidebar no longer repeats the repository name, the commit panel folds
  away while there is nothing to commit, and the status bar shows when you
  last fetched instead of the branch.

### Fixed

- **Sparse checkouts.** In a repository set up with `git sparse-checkout`,
  every file left out of the working tree was listed as deleted under
  Unstaged, and the repository counted as having uncommitted changes, which
  blocked switching branches. *Stage All* would have staged all those
  deletions, a stash wrote every left-out file back to disk, and checking out
  a branch that changed a left-out file was refused. rgitui now reports
  what `git status` reports, *Stage All* leaves those files alone, and in a
  sparse checkout stashing and checking out go through git itself, which
  keeps them out. (fixes #116)
- **Interface polish.** Selecting text in a diff shows one highlight: the
  row under the pointer and the row the drag started on are no longer tinted
  on top of it. Long tooltips wrap instead of running off the window, and
  the AI-commit filter's tooltip says what it shows and what a click does on
  two short lines. A panel's resize handle lights a single line, not a band
  over the border. The graph column keeps room for five lanes, so the hash
  and message columns stop jumping sideways as branches scroll into view.
  The commit search field no longer touches the edges of its bar.
- **A stranger's face on your commits.** When an author's email address had
  no Gravatar, rgitui searched GitHub for an account with the same full name
  and showed the first match, so commits by anyone with a common name carried
  someone else's picture. An avatar now comes only from the author's email
  address: a GitHub no-reply address, Gravatar, or the account GitHub itself
  attributes that address's commits to. An author none of those know is shown
  by their initials, and an author's name is no longer sent to GitHub. Avatars
  remembered by earlier versions are looked up again. (#112, fixes #110)
- **Menus and buttons in the default theme.** In Catppuccin Mocha and
  Dracula, hovering a menu row showed nothing, filled buttons had no fill,
  and a disabled button looked the same as an enabled one.
- **Keyboard commands stopped working** after switching the bottom panel
  away from a diff that had focus, until something was clicked.
- **Signing commits with no key entered** failed every commit, although the
  setting said to leave it empty to use git's default key. Signing follows
  your git configuration by default now, and merge commits are signed too.
- **Signing in to GitHub twice** added a second, empty account, which could
  leave pull requests and issues unauthenticated.
- **Whitespace-only changes were invisible** in a diff: lines differing only
  in trailing spaces or line endings looked identical.
- **Split view** showed stripes beside a wrapped line, and ignored the wrap
  setting.
- **Renamed files** appeared as a deletion and an addition.
- ***Restore Last* on the home screen** always failed, and *New Workspace*
  opened the repository picker.
- **The commit details** kept showing the previous commit until the next
  diff had loaded.
- **Five command palette commands** only showed a hint to use the sidebar.
- **A large font size** pushed the Commit button out of reach.
- ***Show Line Numbers in Diff*** did nothing.

## [0.6.0] - 2026-12-01

An interface release. Every panel was reviewed: dialogs, hover, selection and
focus now behave one way throughout, text fields are rebuilt on a real editing
model, and short, consistent transitions replace instant pops (with a setting
to turn them off). The diff pane can show a whole file, render Markdown and
SVG, and display images. Pull works with uncommitted changes, with an
optional autostash. Rendered pull request and issue text is readable on dark
themes again, and Ctrl+Z in a text field no longer opens Create Stash.

> **Linux users:** saved tokens (GitHub, AI providers) move from the kernel
> session keyring to the Secret Service (GNOME Keyring, KWallet and others),
> so they now survive a logout or reboot. Tokens saved by an earlier version
> are not carried over: enter them once more after updating. A Secret Service
> provider has to be running. Windows and macOS keep their saved tokens.

### Added

- **Pull with AutoStash.** *Git: Pull with AutoStash* in the command palette
  runs the pull with `--autostash`: git stashes your uncommitted changes,
  integrates the remote branch by merge or rebase as the repository is
  configured, and puts the changes back. If the pull stops on a conflict, the
  changes are restored when you continue or abort; if putting them back
  conflicts, they are kept in the stash list as `autostash` and the banner says
  so. When a pull is refused because of uncommitted changes, the failure banner
  offers *Pull with AutoStash* next to *Retry*. (#100)
- **A setting for what Pull does with uncommitted changes.** *Settings →
  General → Pull with Uncommitted Changes* chooses between *Let Git decide*
  (the default), *AutoStash*, which makes every pull an autostash pull, and
  *Require a clean tree*, which is how Pull behaved before. (#100)
- **Quit with Cmd+Q or Ctrl+Q.** *File: Quit rgitui* is in the command palette
  and bound to Cmd+Q on macOS and Ctrl+Q on Windows and Linux, in the main
  window and the Settings window; it can be rebound in `keymap.json`. On macOS
  it is also the Quit item of a new application menu. (#105, closes #104)
- **The whole file, with its changes marked.** *File* beside *Unified* and
  *Split* in the diff header shows the entire file at that revision, with
  added and changed lines marked in the gutter. A global search result opens
  at its line in the whole file. Files over the size limit, binary files and
  submodules say why they cannot be shown. (#109)
- **Images in the diff pane.** A changed image shows before and after side by
  side, an added or deleted one on its own, with its size, format and zoom
  below. *Fit* scales it to the pane and *100%* shows it at actual size; the
  two panes scroll together. (#109)
- **Preview for Markdown and SVG files.** *Preview* renders a Markdown file as
  a document and an SVG as a picture. A changed Markdown file is shown as
  prose, with changed blocks tinted, or the old version beside the new one.
  Images the document links to from the repository are shown inline. (#109)
- **Rendered Markdown can be selected and copied,** in previews, commit
  messages and pull request and issue bodies. Rendering is rebuilt on a full
  Markdown parser, with a type scale, tables, task lists, links and
  highlighted code blocks. (#109)
- **A choice of graph nodes.** *Settings → General → Commit Nodes*, also in
  the graph's *Display Settings*, chooses between author avatars on the nodes
  (the default, as before) and plain dots on the lanes with a small avatar
  before the author's name. (#109)
- **Reduce Motion.** Dialogs, menus, popovers, toasts and tooltips now ease in
  over 100–200ms, loading spinners appear only after 300ms, and line counts
  count up or down to new values. *Settings → General → Reduce Motion* turns
  all of it off. (#109)
- **Sidebar row actions.** A row's actions appear as buttons while the
  pointer is over it, and right-clicking a branch or a stash opens all of its
  actions in a menu. (#109)
- **The reflog can check out and reset** to an entry. (#109)
- **A keyboard shortcuts sheet with a filter.** It is built from the keymap
  in force, so it shows your own bindings and warns about any that collided.
  (#109)
- **Commit message help.** Enter in the summary moves to the description, the
  summary's length is counted against 50 characters and then 72, description
  lines over 72 characters are counted, and a pasted multi-line message is
  split between the summary and the description. (#109)
- **Intel macOS release build.** Releases ship an `x86_64` `.dmg` again,
  built on `macos-15-intel` beside the Apple Silicon one. Each architecture
  is built natively on its own runner. (#107)

### Changed

- **Pull no longer refuses every working tree with uncommitted changes.** It
  checked for changes to tracked files before running git and refused if there
  were any, even when the incoming commits touched other files. Git now makes
  that call: it pulls past changes the incoming commits do not touch, and
  refuses, changing nothing, when one would be overwritten. The failure names
  the files in the way. Git's own `merge.autoStash` and `rebase.autoStash`
  settings now take effect, since the pull reaches git. (#100)
- **Text fields are rebuilt.** Every field now uses the system's text input,
  so IME composition and dead keys work. The caret and clicks move by whole
  characters (emoji and accented letters included), double-click selects a
  word and triple-click a line, undo and redo work per field, long single-line
  text scrolls, multi-line fields grow as you type, text pasted into a
  single-line field is joined onto one line, and the caret stops blinking
  when idle. (#109)
- **On Windows, the title row is the window's caption,** in the main window
  and the Settings window, instead of a second system bar stacked above it.
  Snap layouts, double-click to maximise and the system menu still work.
  (#109)
- **One dialog shape.** Every dialog shares one frame and can be worked
  entirely from the keyboard. (#109)
- **Progress and notifications no longer move the layout.** A running
  operation shows as a spinner in the status bar, and toasts appear at the
  bottom centre of the window. (#109)
- **The command palette ranks by word** and highlights what matched. Commands
  that cannot run right now stay listed below the others with the reason
  (for example *Stage some changes first*). (#109)
- **A diff refresh keeps your place.** The cursor, scroll position and rows
  stay where they were when the working tree changes, so hunks can be staged
  one after another from the keyboard. Keys with nothing to act on say why.
  (#109)
- **Search results are grouped by file.** (#109)
- **The diff layout follows *Default Diff View Mode*** and is kept as you move
  between files. (#109)
- **Every built-in theme meets a contrast floor,** checked by a test. Five
  themes had placeholder, disabled or file-state colours below it and were
  adjusted. (#109)
- **Ref chips follow one rule** in the graph and the detail panel, with `+N`
  for refs that do not fit, and the commit's avatar sits beside its author.
  (#109)
- **The branch and tag dialogs catch more invalid names** before git does: a
  leading `/`, a part starting with `.` and a part ending in `.lock`. (#109)

### Fixed

- **Ctrl+Z in a text field opened Create Stash,** and Ctrl+Shift+Z popped a
  stash. Key bindings ran before the field's own keys; a focused field now
  keeps its editing keys. (#109)
- **Pull request and issue text was black on dark themes.** Rendered text
  inherited no colour; every run now carries its own. (#109)
- **Aborting a rebase left HEAD detached.** *Abort* reset the working tree to
  wherever the rebase had stopped and cleared its state, which left HEAD
  detached on that commit instead of back on the branch. A rebase is now
  aborted by `git rebase --abort`, which returns to the branch as it was.
  (#100)
- **Changes git had autostashed were stranded when rgitui finished the
  operation.** Concluding a merge or aborting any operation in rgitui skipped
  the step where git reapplies an autostash made by `git pull --autostash`,
  `git merge --autostash` or `git rebase --autostash`, in rgitui or in a
  terminal, so the changes stayed out of the working tree and out of the stash
  list. *Continue*, *Abort* and committing a merge now put them back, and a
  reset made while the operation is stopped moves them to the stash list
  first. (#100)
- **Closing the main window was treated as a crash.** Only *Workspace: Home*
  recorded a clean exit, so after closing the window the next launch offered
  crash recovery. On macOS, closing the window also left rgitui running in the
  Dock with no window. Closing the window now quits the app cleanly. (#105)
- **Panel sizes were lost on the next launch.** A launch restores the layout
  from the saved workspace, whose copy was updated only when tabs changed, so
  a resize or graph toggle was dropped however the app was closed. Quitting
  within half a second of a change also cancelled its save. (#105)
- **Esc did nothing in a newly opened Settings window** until you clicked in
  it; the window now takes focus when it opens. Unsaved text in a settings
  field is kept when the window is closed with its close button or the app
  quits. (#105, #109)
- **The Create Stash dialog could not be closed.** (#109)
- **A failed commit lost its message.** The message is now given back, and
  amending a commit can change its message. (#109)
- **Keyboard navigation in the graph did nothing until a row was clicked.**
  (#109)
- **Interactive rebase from the command palette always failed to plan its
  range,** and was refused in any repository whose branch runs down to its
  first commit. The range now runs from the selected commit, and the first
  commit can be the base. (#109)
- **A gap in a graph lane.** When HEAD was one commit ahead of another
  branch's tip, the line into that tip stopped short of it. (#109)
- **After a refresh, sidebar keys could act on a different file.** The
  keyboard cursor was a position in a list that every refresh rebuilds, so
  when a file appeared above it, `s` or `x` staged or discarded the file that
  had moved into that position. The cursor now follows its file. An open stash
  menu closes when the stash list changes instead of acting on whichever stash
  moved into its place. (#109)
- **Global search put matches containing `:` in the wrong fields,** such as
  `port: 8080` or a timestamp. (#109)
- **Bisect log rows could not be clicked.** (#109)
- **Blame and History fell back to the diff on every refresh.** (#109)
- **Toasts announced success before the operation had run.** (#109)
- **Commit details were squashed above a long file list.** With a commit that
  changed many files, the author, refs and message shrank to a few lines; the
  file list now takes the room below them. The file filter field was also cut
  off at the bottom.

### Internal

- **GPUI follows Zed `985bbf42`,** 1,275 commits newer, and the toolchain is
  Rust 1.100.0. Dependencies move to git2 0.21, keyring 4, rfd 0.18, md5 0.8,
  similar 2.7 and sysinfo 0.39. (#103, #108)
- **The release workflow checks its toolchain against `rust-toolchain.toml`**
  again; it had been left on 1.97.1. Every crate is marked unpublishable.
  (#108)
- **Named screenshots from perf scenarios.** A `screenshot` step and
  `scripts/screenshot.ps1` capture the window at a given point in a scripted
  run, against an isolated settings directory. (#109)
- **Three rounds of review on #109** fixed 32 issues before merging. Codex was
  out of review quota for the PR, so local reviewers stood in for it.

### Known limitations

- **Simplified Chinese does not yet cover the strings added in this
  release.** About 430 of them show in English until they are translated;
  *Settings → Appearance → Language* shows the count.
- **Cmd+Q and the macOS application menu have not been tried on a Mac.**
  They were built and tested on Windows.

## [0.5.1] - 2026-11-05

A localization and performance release. The interface can be shown in another
language, starting with Simplified Chinese. On integrated GPUs, browsing commits
and hovering no longer drop frames: hover feedback that trailed the pointer by
50–150ms now keeps up with it. rgitui also stops starting `git` processes on
every keystroke and every file save. The commit graph's column now fits the
lanes on screen instead of the widest point of the whole history.

### Added

- **The interface can be shown in another language.** *Settings → Appearance →
  Language* lists *Match system language* and every installed translation,
  each written in its own script with a count of the strings it still leaves
  in English. Switching applies at once, without a restart. New installs and
  existing settings follow the OS language; a Traditional Chinese system stays
  in English rather than being given Simplified characters. Simplified Chinese
  ships first. Translations are JSON files under `assets/locales/`, and a file
  in `<config>/rgitui/locales/` is layered over the shipped one, so a
  translator can work against a release build. (#57)
- **Simplified Chinese covers the interface.** The toolbar, sidebar, commit
  graph, commit panel, detail and diff panels, settings, dialogs, the pull
  request and issue panels, interactive rebase, bisect, blame and history are
  translated, along with relative dates and what git operations report: what
  is running, what finished and why something failed. Translation by
  @VedaChen. (#89, #91, #92)

### Changed

- **The graph column fits the lanes on screen, up to a cap you can drag.** It
  was sized to the busiest row anywhere in the loaded history with no limit, so
  one wide stretch far down a large repository widened every row, squeezed the
  Message column to a few words, and only ever grew with *Load more commits*.
  It now measures the rows in view, grows at once and shrinks 400ms after
  scrolling stops, and never passes `graph_column_max_width` (270px by default,
  about 12 lanes). Drag the right edge of the Graph header to change it. Lanes
  cut off by the cap fade out, and a commit whose lane is past the edge is
  pinned there with a `›` marker. (#93)
- **Blame and History are prepared once a diff settles.** They used to start a
  `git blame` and a `git log` for every diff shown. They now wait until the diff
  has been on screen for 250ms, so their tabs stay in the loading state that
  much longer after a selection, and stepping through commits runs neither.
  (#98, closes #96)
- **The working-tree node's dashed outer ring has finer dashes.** It is drawn
  with gpui's dashed border; keeping the old eight bold dashes would cost a
  full-window render pass in every frame that shows it. (#95)

### Fixed


- **Retrying a failed force push pushed without `--force`.** The retry decided
  whether to force by looking for "force push" in the failure message, which
  never contained it, so the retry was a plain push that the remote rejected.
  A force push is now its own kind of operation and its retry repeats it. (#90)
- **Conflicts, auth failures and up-to-date pulls were missed when git speaks
  another language.** rgitui recognises these by git's English output, and a
  localized git translates them; ahead/behind counts were lost the same way.
  git is now run with `LC_MESSAGES=C`, so its messages are always English
  while dates, sorting and encodings stay as the user has them. (#90)
- **The Message column could disappear in a narrow panel.** The graph column
  took the width first; the Message column now keeps 200px and the graph gives
  way. (#93)
- **The "Select a file to view changes" card spilled over the sidebar.** In a
  diff column narrower than the card, it overflowed on both sides and covered
  sidebar and detail-panel controls. It now shrinks, wraps its text and stays
  inside the column, and so do the loading and error cards. (#98, closes #97)

### Performance

Measured with the `rgitui_perf` scenarios on `--profile perf` builds, on a
Ryzen 7 5700U laptop with its integrated GPU (NixOS, Hyprland, 60Hz).

- **The graph no longer makes the GPU redraw the whole window several times a
  frame.** gpui renders each run of paths in a full-window, 4× multisampled
  pass. Graph dots, rings and approach lines were paths, and rows painted into
  their neighbours, which stopped gpui merging them, so a screen of rows cost
  5–8 such passes per frame. Dots, rings and straight lanes are now quads and
  every row stays inside its bounds. Scrolling the graph (`graph-scroll`):
  path passes per frame **6–8 → 0–1**, dropped frames **32 → 4** of about 580,
  frame interval p95 **26.1ms → 17.2ms**. (#95)
- **Hovering redraws only the panel under the pointer.** Every hover rebuilt,
  laid out and painted every panel. The sidebar, graph, diff viewer, detail
  panel and commit panel are now cached and redraw only when they change.
  Sweeping the pointer over the window (`hover-sweep`): main-thread draw p50
  **10.1ms → 1.5ms**, p95 **11.0ms → 6.7ms**. (#95)
- **Stepping through commits no longer starts two `git` processes per step.**
  Moving the selection 500 commits through this repository started 999 `git`
  processes, mostly `git blame` and `git log` for commits already passed.
  Now it starts **8**, total CPU time (rgitui plus its `git` processes) falls
  **38.6s → 25.1s**, frame p95 **18.9ms → 17.2ms**, and the app's own heap peak
  **34.1MB → 22.9MB**. (#98)
- **Saving a file or staging no longer reloads the commit history.** Every
  watcher refresh, stage, unstage and discard reran `git log` over the whole
  loaded history, about 1,000 commits. The last list is now reused while no
  ref, HEAD, limit or author filter has changed. Index-only operations also
  stopped recomputing ahead/behind counts and merged flags they cannot change,
  a `git for-each-ref` and two history walks each time. Ten stage/unstage
  cycles (`staging-churn`): `git` processes **42 → 8**, CPU time
  **11.4s → 6.7s**, finished in **6.2s instead of 8.8s** with no dropped
  frames. Ten saves from an editor (`external-edits`): **15 → 5** processes.
  (#98)
- **One `git` process fewer when a repository opens:** opening a tab ran an
  ahead/behind pass before any branches had loaded. (#98)

### Internal

- **`hover` replay step and `hover-sweep` scenario** for measuring hover
  feedback, and an **`external-edits` scenario** that saves tracked files from
  outside the app. (#95, #98)
- **`staging-churn` runs again.** Its `dirty` step stopped its tree walk early,
  which libgit2 reports as an error, so the scenario had failed at step 1 on
  every run. (#98)
- **Release builds drop thin LTO and the single codegen unit.** The release
  profile is now Cargo's default, which rebuilds the workspace crates 2.6×
  faster (209s → 79s) for draw times within run-to-run noise. The binary is
  larger: 58 MB → 86 MB, or 20 MB → 23 MB compressed. (#99)
- **CI no longer builds a release binary on every push,** caches less, and
  cancels superseded pull-request runs. Release builds start without waiting
  for the test gate, which still has to pass before anything is published. (#99)
- **macOS CI and release builds run on `macos-15`.** GitHub no longer accepts
  jobs for `macos-14`, so the macOS check was cancelled before it started. (#99)

## [0.5.0] - 2026-10-07

A conflict-resolution and AI release. Conflicted files open in a three-way
resolver that saves and stages the result, and they can no longer be staged
with their conflict markers left in. AI commit messages are rebuilt around five
providers, each with its own key and a model list fetched from the provider,
and generation can now be stopped, redone and undone. The commit graph can be
hidden, a detached HEAD says where it is and offers the way back, and keyboard
shortcuts keep working after a dialog closes.

> **Upgrade recommended:** with *Use AI tools* on, which was the default, the
> model could ask for `.env`, private keys and other credential files in the
> repository and have their contents sent to the AI provider. Stage and Stage
> All also staged a conflicted file as it stood, conflict markers included.

### Added

#### Conflict resolution

- **Conflicted files open in a three-way resolver.** Clicking one in the
  Unstaged list, or its new *Resolve* button, shows each conflict with Current,
  Result and Incoming side by side. A conflict takes *Use Current*, *Use
  Incoming*, both sides in either order, or *Reset* (`1`, `3`, `b`, `Shift+B`,
  `0`), and *All Current* / *All Incoming* fill whichever are still unresolved.
  *Save & Stage* (`Ctrl+Enter`) writes the file and stages it once every
  conflict has a result, keeping the file's exact bytes, CRLF line endings and
  a missing final newline included. In 0.4.1 a conflicted file opened as an
  ordinary diff with the markers in it. (#78, closes #77)
- **Conflicts with no text to merge are resolved as a whole file.** Binary
  files, symlinks, submodules and modify/delete conflicts offer *Use Current*
  or *Use Incoming* for the whole file, and choosing the deleted side stages
  the deletion. (#78)
- **A conflict that needs hand-editing can be finished in an editor.** The
  Result is filled by choices, not typed into. *Open File* (`e`) opens the
  working copy in the configured editor, and *Stage Working Copy* stages it
  after checking that no conflict markers are left. (#78)
- **The resolver will not overwrite what it has not seen.** Saving is refused
  when the conflict changed in the index, or the file changed on disk, while
  the resolver was open. (#78)

#### AI commit messages

- **OpenRouter joins Google Gemini, OpenAI, Anthropic and DeepSeek**, and
  Settings > AI is rebuilt as a list of providers. Each one keeps its own API
  key in the OS keychain and its own model, so switching provider no longer
  means re-entering a key and losing the model choice. *Test* checks a key
  against the provider, and *Get a key* opens the page where one is created.
  (#79)
- **The model list comes from the provider.** A searchable picker replaces the
  fixed row of model buttons and lists what the provider currently offers,
  with each model's context size and, where the provider reports them, its
  price and whether it supports tools. *Cheap*, *Tools* and *Free* narrow the
  list, and an id that is not listed can be typed and used. A saved model the
  provider no longer lists is flagged with a suggested replacement. The list is
  cached, falls back to one shipped with rgitui, and has a *Refresh* button.
  (#79, #82)
- **Custom endpoints for OpenAI-compatible providers.** *Base URL*, under
  *Advanced*, points OpenAI, DeepSeek or OpenRouter at a gateway or a local
  server, and a custom endpoint works without an API key for servers that do
  not ask for one. The URL must be `https://`, or `http://` for localhost, and
  Settings names the host the key will be sent to. (#79)
- **Generation shows what it is doing, and can be stopped, redone and
  undone.** While it runs, the commit panel names the step, such as *Reading
  src/main.rs* or *Thinking…*, beside a button that stops it. Afterwards
  *Regenerate* asks again, its menu regenerates in another commit style for
  that one request, and *Undo* restores the message the AI replaced. (#79,
  #80)

#### Interface

- **The commit graph can be hidden** with `Ctrl+Shift+G`, the chevron in the
  bottom panel's tab bar, or *View: Toggle Commit Graph* in the palette, so the
  diff fills the center column. The choice is saved with the layout. The diff
  viewer is no longer capped at 600px either: it can grow until the graph is
  down to 120px. (#83, closes #81)
- **A detached HEAD says so, and offers the way back.** A banner names the
  commit HEAD is detached at, with *Show in Graph* and a *Return to* button for
  the branch HEAD was on, or *Switch Branch…*, which opens the branch list in
  the sidebar, when there is none. The same move is in the palette as *Git:
  Switch to Previous Branch*, which works like `git switch -` and can be given
  a shortcut. (#86, closes #85)
- **Line counts in the Staged and Unstaged lists.** The ⋯ button on either
  header toggles a +N −N count and bar beside each file. The choice is saved and
  off by default, and the counts are not computed while it is off. (#87)

### Changed

- **Stage and Stage All leave conflicted files alone.** In the Unstaged list a
  conflicted file's Stage and Discard buttons are replaced by *Resolve*.
  Staging one is refused with a pointer to the resolver, and Stage All stages
  everything else and skips conflicted files without saying so. Both used to
  stage the file as it stood, conflict markers included. A file resolved by
  hand is staged with *Stage Working Copy* in the resolver. (#78)
- **Double-clicking a commit checks out its branch.** When a local branch
  points at the commit, that branch is checked out instead of detaching HEAD at
  the same commit; when it is the current branch, a toast says it is already
  checked out. Commits with no local branch still detach, and *Checkout
  commit* in the context menu always does. (#86)
- **HEAD is easier to find in the graph.** Its badge reads *→ HEAD*, or *→ HEAD
  (detached)*, and the row keeps its marker while selected. A detached HEAD's
  row is tinted in the warning colour rather than a blue that read as a
  selection. The title and status bars name the commit a detached HEAD is on
  instead of just "detached". (#86)
- **The AI button says why it is unavailable.** It reads *AI is off*, *Add an
  API key* or *Stage files to use AI*, and the first two open Settings > AI.
  AI errors stay on screen with an *Open Settings* button. (#79)
- **AI settings are renamed, and the Settings window has no Save button.**
  *Inject project context* is now *Include project context*, and *Use AI
  tools* is *Let the model read files*. Text fields save on Enter or when they
  lose focus. (#79)
- **AI settings and keys are migrated on first launch.** The saved API key is
  copied to the active provider's keychain entry, and the old entry is left in
  place so 0.4.1 still finds it. A saved `gemini-2.0-flash` (the old default),
  `gemini-1.5-flash`, `gemini-1.5-pro`, `claude-sonnet-4-5-20241022`, `o1`,
  `o1-mini`, `o3` or `o4-mini` is replaced with its provider's new default,
  and any other saved model is kept. (#79)
- **Less of a large change is put in the AI prompt.** The staged diff is cut
  off at 40 KB rather than 200 KB, and the list of changed files at 8 KB. With
  tools on, the model reads what it needs beyond that. (#79, #80)
- **The Tags section stops growing at 8 rows** and scrolls, like Branches.
  (#87)
- **Badges have tighter corners**, and two-letter initials in co-author avatars
  are sized to fit instead of looking squashed. (#87)

### Fixed

#### AI commit messages

- **The AI could be handed `.env` and other secrets.** With tools on, a file
  request was refused only when the path left the repository, so a model that
  asked for `.env` got it. File reads now refuse `.git/`, credential and key
  files (`.env*`, `credentials*`, `secrets*`, SSH keys, `.pem`, `.key` and
  similar) and anything git-ignored, and the file listing leaves out
  git-ignored paths too. (#79, #80)
- **The Gemini API key was sent in the request URL.** It now goes in a header.
  (#79)
- **Anthropic never produced a commit message with tools on**, which was the
  default: the first request was sent with an empty conversation. (#79)
- **Generation with tools could end in "Max tool iterations reached" and no
  message.** The model had three rounds and could spend all of them asking for
  context. It now has eight, is reminded as they run out, gets no tools on the
  last round so it has to answer, and a draft it wrote alongside a tool request
  is kept. (#80)
- **A stalled request left the spinner running.** There was no timeout and no
  way to cancel. A request now times out after 60 seconds and a whole
  generation after 180. (#79, #80)
- **A generated message could land in another tab's commit box.** The result
  went to whichever tab was active when it arrived; it now goes to the
  repository it was generated for. (#79)
- **`Ctrl+G` sent a request with AI turned off.** Only the button checked; the
  shortcut and the palette now follow the same rules. (#79)
- **A fresh install showed no model selected**, because the default was not in
  the list of models offered. (#79)

#### Keyboard and focus

- **Keyboard shortcuts stopped working after the command palette or a dialog
  closed**, until a panel was clicked. Focus is now handed back whenever an
  overlay closes, and whenever the panel holding it is swapped out: Esc in
  Reflog, File History, Blame, Submodules, Bisect or Search, or switching tab.
  (#84, #86)
- **The Stash button and `Ctrl+Z` showed nothing** once a repository was open;
  the stash dialog is drawn again. (#84)
- **The command palette could offer commands for a state the repository had
  left.** Which stash, changes and remote commands it lists was decided from a
  snapshot that a background refresh did not rebuild, so a command stayed
  hidden, or on offer, until a selection or tab change rebuilt it. (#86)
- **Arrow keys in the diff viewer lost their place.** With wrapping off, moving
  past the bottom edge scrolled a full page; the first press started from the
  top of the file rather than the top of the screen; and a clicked line did
  not move the cursor. The cursor now moves one row at a time from where you
  are looking, and switching between unified and split keeps the scroll
  position. (#87)

#### Interface

- **Sidebar popovers and the stash menu stayed open** after a click in another
  panel, such as the graph. They now close on a click anywhere outside them.
  The remote branch filter also opens under its own button instead of at the
  top of the sidebar. (#87)
- **Rename Branch offered to rename a branch called `HEAD`** while HEAD was
  detached, and the title bar named it as if it were a branch. (#86)

#### Packaging and builds

- **Linux packages reported version 0.1.0.** The AppImage's desktop entry now
  carries `X-AppImage-Version`, and the AppStream metainfo lists every release,
  so AppImage managers and software centres show the real version. A test fails
  when the metainfo falls behind the crate version or this changelog. (#86,
  fixes #85)
- **Debug builds crashed on Windows** with a main-thread stack overflow about a
  second after a repository loaded. Windows binaries now reserve an 8 MB
  stack, the size Linux and macOS already give the main thread. (#84)

## [0.4.1] - 2026-08-26

A performance, correctness and instrumentation release. Opening a large
repository is several times faster and uses roughly half the memory, an
inspected linked worktree is now the single subject of the window rather than a
mix of two checkouts, and the branch panel stops asserting things it never
computed. Underneath all three sits a new measurement harness — the reason the
numbers in this entry are measured rather than estimated.

> **Upgrade recommended:** keyboard shortcuts did nothing on a fresh launch
> until a panel was clicked, and repositories whose trunk is not `main` or
> `master` had every local branch listed as unmerged — inviting deletion of
> branches that were fully merged.

### Added

- **Performance and memory instrumentation harness** (`rgitui_perf`,
  `docs/PERFORMANCE.md`). Feature-gated off by default and absent from shipped
  binaries. Records frame cadence, per-draw cost, action latency, CPU, GPU and a
  *labelled* memory census, and writes a pre-digested `report.json` whose
  `findings` section states what is wrong rather than only what the numbers
  were. Scenarios drive the real keymap → dispatch → render path, with
  record/replay, deterministic corpus generation, `dhat` allocation-site
  profiling, and `rgitui-perf compare` for before/after. (#76)

### Changed

- **The splash screen hands over on readiness, not on a clock.** It waited a
  flat 1500ms regardless of what the repository needed. It now plays its opening
  animation in full and then hands over as soon as the first refresh has
  finished, keeping the splash up beyond that only for a repository that is
  still loading, to a 2500ms ceiling. A freshly initialised repository — which
  has no commits and never will until the first one — no longer waits out the
  full timeout. (#76)
- **"Go Back to Main" is now "Exit Worktree".** Leaving inspection returns to
  whichever checkout rgitui was opened on, which may be on any branch, or be a
  linked worktree itself — so the old label named a destination that was often
  neither. (#75)
- **Worktree inspection ends only when the worktree is gone.** A worktree that
  merely became clean used to throw the user back to the main checkout with the
  sidebar, commit panel and toolbar all swapping underneath. A status thread
  that failed now reports "unknown" rather than degrading to an empty status,
  which was indistinguishable from a clean worktree and triggered the same exit.
  (#75)
- **gpui and the Rust toolchain are updated** (gpui `f3fb4e04` → `24e25552`,
  toolchain 1.94.1 → 1.97.1). The toolchain move is required: the new gpui uses
  `std::hint::cold_path`. (#76)

### Fixed

#### Branch state

- **Branches are no longer reported as unmerged when nothing asked.** With no
  `main`, `master`, `origin/main` or `origin/master` to walk against, every
  branch fell through to "not merged" and was stored as a definite answer. Any
  repository whose trunk is `develop`, and any fork tracking `upstream/*`, had
  the branch health panel list every local branch as unmerged. "Could not ask"
  is now distinct from "asked, and no", and the same applies to ahead/behind
  counts, whose "not computed" sentinel was `(0, 0)` — which is also what a
  branch level with its upstream reports. (#76)
- **A checkout in a terminal no longer leaves "merged into current branch"
  stale.** The watcher now recomputes the merged flags when an answer is
  missing, and the deferred pass retries when a refresh supersedes it rather
  than leaving the flags unset for as long as anything keeps writing to the
  working tree. Carried-forward answers are keyed on the reference point they
  were derived from, so a checkout invalidates "merged into HEAD" and a push no
  longer carries "ahead 3" onto a branch that is now level. (#76)

#### Linked worktrees

- **An inspected worktree's own state stays on screen.** The displayed diff was
  recomputed against the main repository, where a file modified only inside the
  worktree has no changes — so the diff pane emptied itself on every refresh,
  including while compiling. (#75)
- **Filesystem noise no longer wakes constant refreshes.** The watcher's
  gitignore filter held one repository handle and asked it about every event
  path, so a path inside a linked worktree evaluated to a nonsense relative path
  and came back "not ignored" whatever that checkout's `.gitignore` says. There
  is now one handle per watched checkout. The inspected worktree is also watched
  and fingerprinted regardless of the `watch_all_worktrees` setting; until now
  staging inside it went undetected entirely. (#75)
- **Destructive and network operations follow the worktree on screen.**
  Confirming "discard all" while inspecting a worktree stashed the *main
  repository's* work. Clean, push, pull, fetch, force push, stash apply/pop,
  stash-to-branch, reset, and conflict resolution all targeted the wrong tree,
  from the toolbar, sidebar and command palette alike. Push and pull now resolve
  their branch, upstream and preferred remote from that checkout, and "generate
  commit message" describes the files the commit will actually contain. (#75)
- **Conflicts are reported and resolved in the checkout they happened in.** A
  conflicted merge inside a linked worktree records itself under
  `.git/worktrees/<name>/`, so the banner read the main repository's clean state
  and hid conflicts the user was looking straight at — then offered a Continue
  that refused. Banner state, conflict counts, status-bar and toolbar
  divergence counts, and undo entries all derive from the inspected checkout.
  (#75)
- **Retrying a failed network operation goes back where it failed.** The
  originating worktree is recorded on the operation rather than inferred when
  Retry is clicked, including for failures that happen before the task starts —
  a pull with no upstream, a push with no target. Switching inspection between
  the failure and the retry no longer redirects it. (#75)
- **Worktree discovery is correct when rgitui is opened on a linked worktree.**
  That checkout appeared twice while the main checkout had no row at all. The
  three sources are merged and deduplicated by canonical path. A detached HEAD
  no longer renders a short OID as though it were a branch name; the graph row
  reads "Pending changes on detached HEAD". (#75)

#### Keyboard and interface

- **Keyboard shortcuts work on a fresh launch.** Nothing took focus at startup,
  and GPUI resolves an action along the path from the focused node up to the
  root — so every shortcut landed above the workspace's handlers and did nothing
  until a panel was clicked. (#76)
- **Continue finishes the operation that actually stopped.** The conflict
  banner's Continue always dispatched a merge continuation, which refuses
  anything without `MERGE_HEAD`, so a cherry-pick, revert, rebase or mailbox
  application that stopped on conflicts advertised a recovery path that could
  not work. Continuation now follows the repository state. Bisect, which
  advances by judging the checked-out commit rather than by continuing, no
  longer shows the button.
- **Settings → Auth renders its text correctly on macOS.** Wrapping text under
  the scroll container had no definite width during GPUI's measurement pass,
  which the macOS text system could resolve as a one-glyph wrap. (#74, fixes
  #73 — thanks [@cnsky1103](https://github.com/cnsky1103))

### Performance

Measured against a generated 20,000-commit corpus, same profile, same machine.

- **Opening a large repository: 3,291ms → ~514ms to first commits.** Startup ran
  one libgit2 `merge_base` per local branch, twice — 400 walks for a 200-branch
  repository, 94% of a 3.04s snapshot — to compute two booleans that dim a
  sidebar row. Asking the question the other way round costs two revwalks in
  total, and one where HEAD and the trunk agree. Snapshot time went 3,036ms →
  258ms and startup CPU 104.7% → ~7% of a core. (#76)
- **Memory: private bytes 351.2 MB → 228.9 MB** in the shipping configuration.
  A 20 MB profiling buffer was allocated per dispatcher thread in every build,
  profiling or not; the gpui update makes that storage grow on demand behind a
  feature and a runtime flag. (#76)
- **Merged-flag and ahead/behind walks are off the first-paint path,** deferred
  beside each other, with a refresh carrying forward any value the incoming
  snapshot did not compute — so the sidebar no longer flickers between "merged"
  and "unknown" on every watcher tick. Ahead/behind now reads one
  `git for-each-ref` rather than 200 libgit2 walks. (#76)
- **The file watcher stopped polling.** It fingerprinted every loose ref every
  300ms forever — about 2% of a core per open tab, scaling with ref count — while
  the filesystem watcher was already receiving those events and discarding them.
  It now scans only when something under a git directory changed, with a 5s
  fallback for mounts where notify cannot be trusted. (#76)
- **Diff prefetching stays out of the way.** The queue is capped and drained
  newest-first, so holding a key no longer buries the diff being looked at under
  stale speculative work, and it leaves cores free rather than taking four.
  Syntect's per-line highlighter rebuild is hoisted to one per theme, the
  graph's ancestor cache is bounded on entry count and walk depth, and sidebar
  sorting and author deduplication stop allocating per comparison. (#76)

### Internal

- The `perf` feature is built in CI — roughly 2,000 lines across six crates
  previously compiled on no platform, with four census tests red the whole time.
  A `perf` job now runs clippy and tests with `--features rgitui/perf`. (#76)
- CI and release workflows take the Rust version from `rust-toolchain.toml`
  rather than pinning it separately, with a step that fails if the two drift.
  They had already drifted. (#76)
- Expanded regression coverage for worktree discovery and gitignore filtering,
  the merged-flag carry-forward, sequencer continuation, refresh-readiness
  tracking, frame-cadence calibration, and before/after comparison.

## [0.4.0] - 2026-08-12

A major workflow, safety, and interface release. Keyboard shortcuts are now
fully configurable, selected commits can be prepared for squashing directly
from the graph, and content from commits or stashes can be applied or reverted
at file, hunk, or line level. It also closes command-injection and untracked-file
data-loss paths, prevents historical diffs from staging unrelated working-tree
changes, and makes branch-heavy repositories and commit details easier to
navigate.

> **Upgrade recommended:** repository configuration and commit messages can no
> longer inject options or shell commands into network and interactive-rebase
> operations, and fast-forward merges now preserve colliding untracked files.

### Added

- **User-definable keyboard shortcuts.** A hot-reloaded JSONC `keymap.json`
  beside `settings.json` can rebind or remove every command. Invalid entries are
  isolated, overlapping bindings and unreachable chords produce named warnings,
  and the `?` panel reflects the effective live keymap. Generated keybinding
  documentation and a JSON schema provide command-name completion. (#62, closes
  #63)
- **Squash selected commits from the graph.** `Shift`- or primary-modifier-click
  selects a commit range; `s` or the context menu opens the interactive-rebase
  dialog with a squash plan ready for confirmation. Gaps, cross-branch runs,
  root commits, and unsupported merges are refused before execution. (#62)
- **Apply or revert historical diff content.** Commit and stash diffs now offer
  Apply and Revert for the current hunk, selected lines, or the whole file.
  Defaults are `a` / `r` for the selection and `Alt+A` / `Alt+R` for the file,
  and all four commands are rebindable. A three-way merge preserves unrelated
  working-tree edits without touching the index, while overlapping edits fail
  without writing partial results. (#69, closes #70)
- **Exact undo for applied or reverted content.** The original file contents and
  permissions are recorded. Undo restores them only if the file still matches
  the operation's result, protecting edits made afterward and handling created
  or removed files correctly. (#69)
- **Branch filtering for large repositories.** Local and remote branch sections
  have separate filters for name and branch-tip commit age, with local branches
  also supporting **Only my branches**. Visible rows follow UI density: 12 in
  Compact, 10 in Default, and 8 in Comfortable, with scrollbars for the rest.
  (#72)
- **Collapsible commit panel.** The commit form can collapse to a compact header
  and expand again without losing its previous height, leaving more room for
  commit details and changed files. (#72)

### Changed

- **Shortcuts use the platform's primary modifier consistently.** macOS shows
  and uses `Cmd` where Windows and Linux use `Ctrl`; OS-reserved macOS chords
  retain usable Control alternatives, and the Windows/Linux super key no longer
  acts as Control. Labels now render `Cmd` rather than `Super` on macOS. (#60,
  fixes #61; #67)
- **Shortcut dispatch is focus- and context-aware.** Commands are registered as
  GPUI actions instead of a hand-written key handler. Bare panel keys now act
  only in their focused view, overlays resolve Escape through context depth,
  and typeable bindings stand down while a text input has focus. (#62)
- **Commit metadata is denser and clearer.** Local and matching remote refs on
  the same commit are combined into one compact badge with a remote indicator
  and tooltip; signed commits use a lock beside the SHA; horizontal padding is
  reduced; and duplicate co-author trailers are collapsed case-insensitively.
  The compact ref treatment also applies to the graph. (#72)
- **Commit composition uses less vertical space.** Unnecessary space between
  the description and co-author controls is removed, while compact text inputs
  improve the file-search and branch-filter layouts. (#72)

### Fixed

#### Security and data safety

- **Repository-controlled network arguments can no longer become Git options or
  commands.** Remote and branch names are validated before reaching the CLI,
  including names read from repository configuration, and fetch, pull, and push
  pin Git's standard upload and receive-pack programs. (#64)
- **Interactive-rebase messages no longer pass through shell interpolation.**
  Reword messages are written to files consumed by `git commit --file`, and
  rebase scratch data now lives in private temporary directories. (#64)
- **Search and clone operands are option-safe.** `git grep` receives patterns
  through `-e`, and clone URLs are separated with `--`, so leading-dash input
  cannot be interpreted as a Git option. (#64)
- **Fast-forward merges no longer overwrite colliding untracked files.** A safe
  checkout runs before moving the branch ref, names conflicting paths, and
  leaves HEAD and the working tree unchanged when the merge is refused. (#64)
- **Apply and Revert stay inside the worktree.** Traversal paths, symlink or
  reparse-point parents and targets, submodules, split non-regular type changes,
  write races, and stale undo snapshots are rejected before mutation. (#69)

#### Diffs and working-tree operations

- **Historical diffs no longer masquerade as unstaged content or stage unrelated
  worktree hunks.** Commit and stash diffs are explicitly classified, show
  `Committed` or `Stashed`, and cannot emit stage or unstage requests. Stash
  diffs also remain stable across status refreshes. (#65, fixes #66)
- **Untracked files no longer block everyday Git operations unnecessarily.**
  Checkout, pull, merge, cherry-pick, revert, and rebase reject tracked
  modifications while allowing unrelated untracked files; Git still refuses
  when an operation would overwrite one. (#64)
- **Clean Untracked now performs the requested cleanup.** Its dry run reads
  Git's stdout rather than the empty stderr stream, so the real clean executes
  and reports the correct count. (#64)
- **Literal wildcard-like filenames are diffed correctly.** Paths such as
  `data[1].json` are treated as exact filenames rather than pathspec patterns.
  (#64)
- **Diff hunk actions stay inside the panel.** Apply/Revert and Stage/Unstage
  controls are constrained in unified and split headers instead of overflowing
  into adjacent panels. (#72)

#### Keyboard and interface

- **Keyboard commit submission matches the button.** Primary-modifier+Enter now
  respects the Amend checkbox and the staged-changes guard. (#64)
- **Font Size now affects the interface.** The stored preference scales the
  rem-based UI while preserving the previous pixel size at the default setting.
  (#64)
- **Shortcut and focus regressions are corrected.** Space activates sidebar
  rows; `?` does not open help while typing; Enter no longer both opens a result
  and submits a query; affected lists support Home/End; and toolbar and help
  labels advertise the real Fetch and global-search shortcuts. (#62)
- **Commit-details scrolling is independent and predictable.** Short changed-file
  lists stay fixed, a scrollbar appears only beyond four rows, metadata and file
  lists scroll separately, and wheel input over files no longer moves metadata.
  (#72)
- **Scrollbar dragging tracks the pointer continuously.** Drag events refresh
  during movement and are captured and consumed, preventing lag, snapping, and
  interaction leaking into content behind the scrollbar. (#72)
- **Branch-filter popovers render and interact correctly.** Compact inputs are
  no longer clipped, and the popover occludes pointer movement so hover events
  do not leak into branch rows behind it. (#72)
- **Long commit metadata no longer steals the changed-files scroll target.**
  Metadata is bounded to its own scroll region, leaving the file list
  independently hover-scrollable. File search, margins, badges, and row padding
  are tightened to avoid overflow. (#72)

### Performance

- **Worktree refreshes avoid repeatedly reading entire large modified files.**
  Files over 64 KiB are fingerprinted from bounded samples at both ends. (#64)
- **Git ref polling avoids walking and reading every ref every 300ms.** Directory
  and file metadata detect broad ref changes while HEAD, the checked-out branch,
  and `packed-refs` retain content hashing. (#64)
- **Syntax colors avoid format-and-reparse work for every highlighted span,** and
  unused libgit2 network and TLS default features are no longer built or linked.
  (#64)

### Internal

- Added a cross-platform headless GPUI `ViewTest` harness with deterministic
  keyboard and mouse simulation, safe teardown, and disk-free settings
  initialization. (#59)
- Consolidated temporary Git-repository helpers into `TempRepo`, with
  deterministic commits, `main` as the initial branch, byte-stable line endings,
  and Windows-safe cleanup ordering. (#71)
- Expanded regression coverage for keymap conflicts and context resolution,
  historical diff staging guards, Apply/Revert and exact undo, command-injection
  vectors, safe checkout, branch filters, ref compaction, scrolling, and commit
  panel collapse.
- Updated CI and release actions to Node 24-native major versions, removed
  accidentally tracked Python bytecode and obsolete test scaffolding, and
  rewrote implementation comments around current invariants. (#58, #68)

## [0.3.2] - 2026-07-27

A focused follow-up to 0.3.1. Blame and file history are prepared before you ask
for them and stay honestly disabled when a file has neither, diff text can be
selected with the mouse and copied, the commit graph routes dirty worktrees
without disturbing neighbouring lanes, and the sidebar and detail panel now size
their lists to the space actually available instead of stopping partway down the
panel.

### Added

- **Mouse selection in the diff viewer.** Drag across diff rows, or `Shift`+click
  to extend a range from the current anchor, then copy the selected lines with
  `Ctrl+C`. Both gestures are listed in the keyboard-shortcuts overlay.
- **Blame and file-history prefetching.** Whenever a diff is displayed, blame and
  history for that path load in the background, so switching to those views is
  normally instant. Work is single-flight per repository, path, and diff
  generation — entries are reserved before the background task starts, so a fast
  second click cannot launch the same Git command again.

### Changed

- **The Blame and History tabs reflect what the file actually has.** A path with
  no blame or no history leaves its tab dimmed and unclickable instead of opening
  an empty view, and results that fail or return nothing are retained as
  unavailable so the tab stays disabled.
- **File history is anchored to the selected commit.** Opening history from a
  commit diff stops at that commit rather than including changes made to the file
  later on the current branch.
- **The keyboard-shortcuts overlay adapts to the window.** The modal is clamped to
  the viewport, falls back to a single column below 960px wide, and scrolls
  instead of overflowing its categories.

### Fixed

- **Commit-graph routing for dirty worktrees.** A worktree's pending-changes node
  is now placed as a child of its HEAD commit: it reuses the HEAD lane only when
  that HEAD has no visible incoming child and no earlier worktree has claimed the
  lane, and otherwise takes the first free lane with an explicit edge back to
  HEAD. Real lanes pass through the virtual row instead of being consumed by it,
  worktrees sharing a HEAD render as siblings rather than a chain, and a worktree
  whose HEAD lies outside the loaded window no longer draws an edge to a false
  parent. (#56)
- **Sidebar sections stopped short of the panel bottom.** Expanded sections were
  capped at twelve rows, so a long Unstaged list ended mid-panel with unusable
  space beneath it while its remaining files were reachable only by scrolling
  inside that small box. Section heights are now planned from the measured panel
  height: sections that fit keep their content height, and the rest share what is
  left down to a three-row minimum, so the sections fill the sidebar and still
  virtualize.
- **The changed-files list left dead space in the detail panel.** It was limited
  to a fixed 600px regardless of window size. The list now asks for its full
  content height and is the only part of the panel that gives up space, so it
  ends flush with the bottom of the panel and stops shrinking at four rows.

### Internal

- Added `PRODUCT.md` describing the product's users, purpose, design principles,
  and accessibility expectations.
- `LruCache::peek` reads a cached value without disturbing recency order.
- Added regression coverage for worktree lane layout, mouse-selection ranges,
  file history anchored at a commit, sidebar list-height distribution, and
  detail-panel file-list sizing.

## [0.3.1] - 2026-07-19

This patch release makes large repositories and GitHub-backed workflows feel
substantially more immediate. Commit history can now hydrate from a validated
on-disk cache, Issues and Pull Requests are prefetched through a shared bounded
cache, and the graph, diff, sidebar, detail, markdown, avatar, and search paths
avoid their largest redundant computations and renders. It also fixes stale
async results and several repository-edge cases uncovered by the performance
audit.

### Added

- **Persistent commit-history cache.** Recent commit metadata and graph inputs
  are stored atomically using the repository's common Git directory as its
  identity. Exact HEAD/ref fingerprints, a schema version, corruption fallback,
  and generation pruning ensure stale history is never shown as current.
- **Instant GitHub panel warm-up.** Open Issues and Pull Requests begin loading
  as soon as a repository's GitHub remote is known, so the panels are normally
  ready before they are opened. Requests share a memory-only cache with
  singleflight deduplication, ETag revalidation, pagination, and rate-limit
  reset reporting.
- **DeepSeek AI provider.** Settings now offers DeepSeek with the current
  `deepseek-v4-flash` and `deepseek-v4-pro` models, including repository tool
  calls through DeepSeek's OpenAI-compatible chat API.
- **Merged-branch indicators.** Local branches already reachable from the
  current branch now show a green merge icon, matching `git branch --merged`.
- **Untracked-file filter.** The `?N` count in the Unstaged header is clickable,
  making it easy to hide or restore a large untracked-file backdrop per session.

### Changed

- **Repository refreshes are coherent and worktree-aware.** Related watcher
  signals are consolidated into one repository-change event, linked worktrees
  watch both their worktree and common Git directories, and ref fingerprints
  include loose-ref contents rather than timestamps alone.
- **History edge cases are handled consistently.** Annotated tags are peeled,
  detached HEADs remain usable, `origin/HEAD` is preferred when selecting the
  default branch, author filtering is preserved, and duplicate load-more
  requests are suppressed.
- **Network operations fail sooner when a connection stalls** through bounded
  HTTP low-speed and SSH idle timeouts.
- **Global search materializes results in bounded pages.** The first 250 rows
  render immediately and additional pages are expanded on demand, avoiding a
  frame spike for broad `git grep` queries.
- **Tracked changes use semantic filename colors** while untracked files are
  dimmed, so active modifications stand out without widening the sidebar.

### Fixed

- **Stale background work could overwrite newer UI state.** Commit refresh,
  filtering, pagination, ahead/behind calculation, graph computation, diff
  preparation, GitHub requests, and global search now carry request identity or
  generation guards and discard obsolete completions.
- **Diff display cache collisions and cross-mode reuse.** Cache keys now include
  staged state and a full source fingerprint, validate collisions, retain the
  most complete unified representation, and evict by true LRU order under both
  entry and rendered-row budgets.
- **GitHub panels could show data from the wrong repository or authentication
  context.** Repository, resource/filter/search/comment, and auth identity are
  part of cache and request keys; private payloads and credentials are never
  persisted.
- **Global search could open an invisible panel, route through duplicate
  shortcuts, retain stale results, or paint a blank result area.** The panel is
  now owned per repository tab, renders populated rows reliably, scrolls, and
  restores the Diff panel when dismissed.
- **Graph and detail updates could become internally inconsistent.** Commit and
  graph-row snapshots are applied atomically, selection is resolved at apply
  time, and in-flight computations are deduplicated.
- Auth Preferences no longer collapses horizontally in the settings window.
- Hunk staging now emits complete patches, and hunk unstaging correctly reverses
  the selected change instead of applying the staged direction again.
- Completing a clone opens and refreshes the cloned repository in its own tab;
  it no longer replaces the graph data inside the previously active project tab.

### Performance

- **Commit graph startup avoids a fresh history walk when possible.** A valid
  cache is hydrated synchronously for immediate display while writes and cache
  maintenance stay off the UI thread.
- **Diff preparation is shared and bounded.** Syntax highlighting, word diff,
  longest-row calculation, LCS alignment, and three-way preparation run in the
  background and reuse `Arc` snapshots. Speculative neighbouring-commit diffs
  are singleflight with a four-task concurrency cap and bounded batches.
- **Large lists build only their visible rows.** Graph, Issues, Pull Requests,
  sidebar sections, and changed-file trees use bounded virtual scrolling;
  flattened branch/file/tree data is rebuilt only when its source changes.
- **Per-frame cloning and reparsing are reduced.** Graph search is
  allocation-light, commit and diff snapshots are shared, branch health and
  stash presentation are cached, markdown ASTs use a bounded cache, and avatar
  writes/UI refreshes are coalesced.
- **GitHub data is bounded in memory.** The shared service uses a 60-second TTL,
  128-entry LRU, and 16 MiB raw-payload budget, including successful empty
  responses so repeatedly opening an empty panel remains instant.

### Internal

- Added repository-specific contributor guidance in `CLAUDE.md` covering the
  GPUI entity model, background-work rules, crate boundaries, and CI commands.
- Expanded regression coverage for cache invalidation/corruption, stale async
  generations, worktrees and refs, GitHub pagination/cache identity, diff-cache
  collisions and LRU eviction, search paging, and graph computation.

## [0.3.0] - 2026-06-02

A large correctness, safety, and quality release. It closes a cluster of
**data-loss bugs** in the merge / rebase / stash / undo paths, makes
three-way conflict diffs and partial (hunk/line) staging actually work,
adds keyboard accessibility and focus handling across the component library
and every dialog, and removes the dominant per-operation and per-frame
performance waste. Driven by a full engineering audit of the codebase.

> **Upgrade note:** several fixes here change behaviour you may have been
> working around — merge commits now keep both parents, undo no longer
> applies to the wrong repository, and partial line-staging now actually
> stages. If you scripted around any of these, re-check your flow.

### Added

- **Stash with a message.** The toolbar **Stash** button and `Ctrl+Z` now
  open a dialog for an optional stash message instead of stashing
  immediately; an empty message falls back to the default `WIP` stash. The
  message field is focused on open and its length is validated by character
  count (not bytes), so multibyte messages aren't mis-measured.
- **Partial-staging mode indicator.** A **Partial** badge appears next to the
  diff-mode toggle while line-selection staging mode is active (toggled with
  `p`), and the `p` shortcut is now documented in the keyboard-shortcuts help
  overlay.
- **Linux window controls.** On Linux desktops using client-side decorations
  (e.g. GNOME / Wayland) the custom title bar now draws its own
  minimize / maximize / close controls; the close button calls
  `remove_window()` (previously it dispatched an action that was never wired,
  so it did nothing). macOS and Windows are unaffected.

### Fixed

#### Data integrity (merge / rebase / stash / undo)

- **Merge commits dropped their second parent.** Committing during a merge
  wrote an ordinary single-parent commit and left the repository stuck in the
  "Merging" state. It now finalizes a real two-parent merge commit from
  `MERGE_HEAD` and clears the merge state.
- **Amending during a rebase silently aborted the rebase.** It is now refused
  with a clear error instead of throwing away the in-progress rebase.
- **"Continue merge" swept untracked files into the commit.** It ran
  `git add -A` semantics, pulling unrelated untracked/unstaged files into the
  merge commit. It now only finalizes a genuine merge (requires `MERGE_HEAD`)
  and no longer mass-stages.
- **Interactive rebase could corrupt history.** A stale or cross-branch plan
  could be replayed onto the wrong base. The plan is now validated against
  HEAD's real first-parent range, with the base derived from it, and a
  mismatching plan is refused rather than applied.
- **"Stash → branch" branched at the wrong commit.** It created the branch at
  the stash's WIP commit and never checked it out. It now creates the branch
  at the stash's base commit, checks it out, applies the stash, and drops it.
- **Conflicting `stash pop` / `stash apply` failed silently.** A conflict left
  the tree changed but reported nothing. It now refreshes and surfaces the
  conflict so you can resolve it.
- **Undo could run against the wrong repository.** With multiple repository
  tabs open, performing an action in tab A, switching to tab B, then pressing
  Undo ran the reversal against B — recreating a branch or resetting B to a
  commit from A. Undo now routes to the tab the action was performed on (and
  switches to it); if that tab has been closed it refuses with a notice
  instead of touching the wrong repository.
- **Undo of a worktree commit reset the main repository.** Undoing a commit
  made while inspecting a linked worktree soft-reset the main repo to an OID
  taken from the main repo's log. It now soft-resets the worktree's own branch
  using that worktree's real pre-commit HEAD.

#### Diffs, conflicts, and partial staging

- **Three-way conflict diffs never rendered.** Selecting a conflicted file
  showed the empty "Select a file" placeholder instead of the conflict view.
  Conflicts now render, and switching back to a normal file clears the stale
  conflict rows.
- **Partial line-staging never applied.** The patches generated for single-line
  stage/unstage lacked a `diff --git` header, so libgit2 rejected every one of
  them — the feature silently did nothing in shipped builds. Patches now carry
  the header and apply correctly.
- **Hunk/line staging ignored the inspected worktree.** Staging a hunk or line
  from the diff viewer always targeted the main repository's index; while
  inspecting a linked worktree it now stages into that worktree's index.
- **Deletions could not be partially staged.** Deleted lines are now selectable
  for partial stage/unstage, and end-of-file-newline markers are preserved in
  the generated patches.
- **Diff viewer robustness.** The highlighted row and scroll-to-line are
  clamped against out-of-bounds positions; wrap-mode scroll position is
  preserved across refreshes; split and three-way views wrap into columns
  instead of clipping horizontally; and the viewer gains a focus ring,
  shortcut hints, and explicit loading/error states.

#### GitHub (Issues & PRs)

- **Panels showed "No GitHub remote configured" until Settings was opened.**
  They were configured at tab-open time, before the repository's remotes
  finished loading asynchronously, and were never reconfigured. They now
  reconfigure when a refresh delivers the remote, picking up the owner/repo
  automatically; configuration is idempotent and clears the stale error once a
  valid remote is known.
- **Richer, more robust panels.** PR and Issue lists now render label colors
  and markdown bodies/comments and support keyboard navigation; a failed
  comment fetch is scoped to the detail view instead of replacing the whole
  panel with an error; and a newly created PR appears immediately rather than
  waiting on the 60-second cache.

#### Accessibility, dialogs, and UI

- **Keyboard and focus support across components.** Buttons, checkboxes, and
  disclosures gain real disabled states, focus rings, and keyboard activation;
  the text input gains disabled/read-only modes, a focus tint, a working
  font-size setter, and multibyte-safe cursor handling, and **Tab** no longer
  submits the field.
- **Dialogs are keyboard-usable on open.** The branch, tag, rename, stash,
  stash-branch, confirm, and clone dialogs focus their input on open; the
  create-PR description field is multiline; and the theme editor is responsive,
  Tab-traversable, and surfaces invalid-hex feedback.
- **Clone dialog gives feedback.** Submitting a clone previously hid the dialog
  immediately with no progress or result. It now stays open in a "Cloning…"
  state, then closes on success (with the repository loaded) or shows the error
  inline on failure so you can fix the URL/path and retry.
- **Tabs and toasts.** A tab's close button no longer activates the tab it
  closes and has a larger hit target; toast severity is no longer conveyed by
  color alone (a severity label and accent bar are added) and toasts can be
  dismissed.
- **Settings window.** The Accounts & Credentials section fills the window and
  resets its scroll position when switching sections; the feedback banner is
  dismissible, auto-clearing, and moved out of the scroll area; a **Save**
  button commits pending edits; the device-flow login can be cancelled and
  honors expiry; and detected-tool lists scroll.
- **Safer text handling.** Commit-message copy is now character-safe (it
  previously sliced on a byte index and could panic on multibyte messages),
  AI diff/context truncation is UTF-8-safe, and a corrupt settings file is
  quarantined rather than crashing the app on load.
- **Sidebar correctness.** Keyboard highlight maps to the correct
  (virtualized) row, file sections get navigation entries, worktrees are
  virtualized, and several panels no longer call `refresh()` from inside
  `render()` (which caused a notify storm).

### Changed

- **Scrollbar drag no longer resets** mid-drag (the drag state is persisted
  across re-renders).
- **Layout.** Panel-resize bounds are now unified between dragging the handle
  and keyboard resizing; the welcome screen scrolls; and the center pane keeps
  a minimum width on narrow windows.
- **Theming.** Placeholder text now meets WCAG-AAA contrast, and the dead
  JSON theme loader was removed so themes have a single source of truth.

### Performance

- **Staging no longer triggers a full repository scan.** Stage, unstage,
  discard, and hunk/line operations previously ran the full repo-wide refresh
  — ahead/behind graph walks for every branch plus a fresh `git log` — even
  though none of those can change from staging. They now use a lightweight,
  per-worktree-cached refresh and recompute ahead/behind off the critical path.
- **Less per-frame and per-operation waste.** Graph ancestry is memoized
  (previously O(n²) per render); commit and prefix vectors are shared via
  `Arc` instead of cloned; the detail and sidebar file lists are virtualized
  and no longer clone every row each frame; the branch-filter recompute is
  cached; an O(n²) hunk scan was removed; and the diff viewer only computes its
  longest row when it actually needs it.
- **A coherent refresh/watcher spine.** Commits are ordered topologically;
  pagination is cursor-based so no commit is dropped when refs change between
  pages; the "My Commits" author filter is preserved across watcher- and
  operation-driven refreshes; the watcher no longer zeroes branch ahead/behind
  on every event; a refresh-generation guard drops stale background refreshes;
  and `.git` change detection is content-aware.

### Internal

- Expanded unit-test coverage for the authentication helpers and toolbar
  events.

## [0.2.2] - 2026-05-25

A UI polish and stability release: a crash when opening the theme editor is
fixed, the Settings pages scroll again, and the left sidebar and welcome screen
get layout corrections.

### Fixed

- **Crash when opening the theme editor.** Clicking **Edit Theme** in Settings
  closed the Settings window while the workspace was mid-update, causing a
  reentrant-update panic that aborted the app. The window-close cleanup is now
  deferred until the in-progress update finishes, so the editor opens cleanly.
- **Settings pages could not be scrolled.** The content was vertically centered
  with no bounded height, so longer pages were clipped and the scroll wheel did
  nothing. The settings area now fills the window height and scrolls from the top
  as expected.
- **Theme editor had square corners.** The header and footer bars painted square
  corners over the modal's rounded edges; their outer corners now follow the
  12px radius so the dialog is uniformly rounded.
- **Worktree count hidden in the sidebar.** At the default width the worktree
  count beside **New Worktree** was pushed off-screen. The count is now pinned
  and the button yields space first.

### Changed

- **Sidebar sizing and collapsing.** The default sidebar width is ~15% wider, a
  minimum width is enforced (both when dragging the resize handle and when
  loading a saved width), and branch rows with ahead/behind (`+x -y`) badges now
  truncate and align identically to rows without them.
- **Recent repositories and workspaces on the welcome screen.** Each list now
  shows the five most recent entries with more vertical spacing between rows.


## [0.2.1] - 2026-05-20

### Fixed

- **Settings: Auth page layout broken on Windows 11.** The Auth page was misaligned in the normal window state and only rendered correctly after maximizing the window. Removed a conflicting `.h_full()` CSS property from the settings-page-shell container.

### Changed

- **Rebase: ghost preview for drag-to-reorder.** Visual ghost element follows the cursor when dragging commits to reorder them in the rebase todo list.
- **Diff: clear detail panel on working-tree refresh.** Detail panel properly cleared when working-tree diff refreshes, preventing stale content.
- **Detail panel: Flat/Tree file view toggle.** Folder/File icon button in the toolbar toggles between flat and tree file views.

### Added

- **Rebase: drop indicator line.** Accent-colored drop indicator line appears at the target position during drag-to-reorder.


## [0.2.1] - 2026-05-20

A reliability release centered on **GitHub authentication** and the **diff
viewer**. GitHub tokens now persist across restarts, public repositories no
longer require a token to browse issues and pull requests, and a cluster of
diff-viewer/file-watcher state bugs are fixed. It also lands a real directory
tree for the changed-files list and a drag-to-reorder preview in interactive
rebase.

### Added

- **Flat/tree toggle for the changed-files list** in the detail panel. Switch
  between a flat list (full paths) and a real directory tree with collapsible
  folders and single-child-chain compaction (e.g. `crates/foo/src` renders as one
  node). Press `v` or use the toolbar button; the toggle is disabled during file
  search or when there are no changes. (#24)
- **Ghost preview when reordering commits** in the interactive rebase modal — a
  floating, theme-matched copy of the dragged row tracks the cursor. (#37)

### Fixed

- **GitHub tokens persist on first connect.** A newly added provider — including
  the first device-flow sign-in — had its token silently dropped on save while
  Settings still reported "Connected", so Issues/PRs showed "GitHub token
  required" and it never survived a restart. Tokens are now written to the OS
  keyring unconditionally, the auth runtime is resolved from the keyring on every
  startup, and the Settings "Connected" badge reflects the actually-resolved
  token rather than a stale flag.
- **Public repositories no longer require a token** to view issues and pull
  requests. The panels now fetch unauthenticated when no token is configured and
  only prompt for sign-in on a genuine authentication/visibility failure; that
  prompt notes organization repos may need a fine-grained PAT approved by an org
  owner.
- **Diff content is no longer wiped by unrelated repository changes.** The
  working-tree refresh is gated to working-tree diffs (commit and three-way diffs
  are left intact) and ignores gitignored paths, and a generation guard prevents a
  slow background refresh from clobbering a newer selection or its detail panel.
- **Stale diff previews after an in-place edit.** The diff viewer compares hunk
  content, not just hunk/line counts, so a same-shape edit is detected; it clears
  when a displayed working-tree file loses all its changes (e.g. after discard).
- **The wrap-mode diff scrollbar keeps a constant thumb size** while scrolling
  instead of resizing as rows are measured, and stays grabbable.
- **Background refreshes no longer truncate commits paged in via "load more."**
- Removed `#[allow(clippy::too_many_arguments)]` attributes in favour of params
  structs, and made GitHub provider host-matching case-insensitive.

## [0.2.0] - 2026-05-12

This release moves the **Settings UI into its own OS window**, adds **clone-from-URL**
support with a folder picker, ships a new **Cream & Blue** light theme, and delivers
a wave of polish across the command palette, dialogs, and graph view. A new
per-worktree refresh cache cuts background CPU during file-system churn.

### Added

- **Clone repositories from a URL.** The Repo Opener now has a **Clone** button
  that opens a dedicated dialog with URL and Path fields. The dialog includes a
  **Browse** button that opens an OS folder picker and auto-appends the repo
  name parsed from the URL (so picking `~/Github` with
  `https://github.com/user/repo.git` fills `~/Github/repo`). Clone tries
  in-process `git2` first and transparently falls back to system `git` with the
  configured HTTPS credentials. Resolves #32.
- **Settings now opens in a dedicated OS window** (`Ctrl+,`), not an overlay.
  Window position and size are persisted across sessions, and the workspace and
  settings windows talk over a cross-window action channel so theme changes and
  settings updates apply live.
- **Cream & Blue light theme.** A warm near-paper light theme with cool-grey
  element layers and a Xero-style cyan-blue accent, intended as a more formal
  alternative to Catppuccin Latte.
- **Detail-panel view-mode toggle button.** A Folder/File icon in the detail
  panel toolbar toggles between Flat and Tree file views, alongside the
  existing `v` keyboard shortcut. The `v` shortcut is now documented in the
  Navigation section of the in-app shortcuts help.
- **Inline descriptions in the command palette.** Every command now shows a
  short description next to its label. Long descriptions truncate with an
  ellipsis and a hover tooltip shows the full text. The palette itself is
  wider (480 → 720 px) so descriptions fit on common displays.
- **Debian packaging.** The release pipeline now builds a `.deb` alongside the
  AppImage / tarball, with the necessary `.desktop` and AppStream metadata.

### Changed

- **Command palette redesign.** Widened to 720 px, the heavy focused-blue
  header underline replaced with a muted separator (the input renders its own
  focus outline), and the navigate / select / dismiss footer switched from a
  fixed 32 px row to padding-driven sizing so the labels aren't clipped at
  small font metrics. Inter-label gap and modal max-height tuned to match.
- **Settings secret fields commit on Enter, not on every keystroke.** The 10
  fields that round-trip through the OS keychain (GitHub token, AI API keys,
  Git provider tokens) no longer write to the keychain per character. Live UI
  still updates as you type; the actual save happens on submit.
- **Create-PR base branch defaults to the detected default branch.** Reads
  `refs/remotes/origin/HEAD` and falls back to `main` only when unavailable, so
  repositories whose default branch is `master` (or anything else) no longer
  get a stuck "main" placeholder.
- **Fuzzy file-search results are sorted by relevance.** The Ctrl+P-style fuzzy
  filter previously returned matches in repo order; it now ranks by fuzzy
  score, surfacing tighter character-position matches first in both flat and
  tree views.
- **CI is pinned to Rust 1.94.1** (matching `rust-toolchain.toml`) so a stable
  bump no longer fails fmt checks on otherwise-green commits.

### Fixed

- **Diff preview now refreshes after stage / unstage / discard.** The diff
  viewer was holding the pre-action contents until you re-selected the file.
  It now subscribes to `GitProjectEvent::StatusChanged` and recomputes the
  diff for the currently displayed file when its status changes. Fixes #31.
- **Theme editor / clone / stash-branch dialogs render with a repo open.**
  These three dialogs were only attached to the no-tabs welcome layout, so
  clicking "Edit Theme" or "Clone" while a repo was open flipped their
  internal `visible` flag but rendered nothing. They are now in the tab-open
  render tree too.
- **Clone dialog is no longer hidden behind the Repo Opener.** Welcome-screen
  z-order was inverted so the clone dialog sits above the opener it was
  launched from.
- **Settings window closes when "Edit Theme" is clicked.** The theme editor
  lives in the workspace window; previously the settings window stayed on
  top, hiding the editor. Settings now closes when the editor is requested.
- **Graph column headers align with their data rows.** The right-side header
  hosts both the "my-commits" filter and the display-settings gear (52 px
  total), but the trailing row spacer was still sized for a single button,
  so Author / Date were pushed left of their columns. Hash / Message also
  ignored the per-row 16 px drag-to-rebase grip. Both spacers are now in the
  header, and the Author / Date drag-resize math is updated accordingly.
- **Graph display-settings popover no longer leaks hover** into the commit
  rows behind it. The popover only stopped left-click propagation, so
  mouse-move still reached the underlying rows.
- **Dialog buttons no longer overflow on narrow modals.** Branch / Confirm /
  Create-PR / Stash-Branch / Tag dialogs lay their button row out below the
  keybinding hint instead of squeezing it onto a single horizontal strip.
  Branch dialog gains `flex_nowrap` to prevent button truncation. Fixes #30.
- **GitHub 403 errors are now actionable.** OAuth-App access restrictions and
  SAML SSO enforcement messages are rewritten into a single readable
  sentence, and long error text wraps inside a 480 px container instead of
  pushing the layout horizontally in the Issues / Pull Requests panels.
- **GitHub OAuth device-flow polling cancels with the window.** Previously the
  polling future was detached and could run for ~15 minutes after the
  settings UI was dismissed; it is now bound to the settings entity.
- **Settings window bounds save only on close**, not on every render frame
  during a drag.
- **Splash screen top corners squared** so they align with the title bar.

### Performance

- **Per-worktree diff-stat cache.** `GitProject::refresh()` and the watcher
  loop now share a `WorktreeStatusCache` keyed on path + status flags +
  staged blob OIDs + workdir mtime/size for modified files. Watcher-triggered
  refreshes skip the expensive `batch_diff_stats()` scan when the fingerprint
  is unchanged, cutting CPU during background file-system churn while typing
  in another editor.

### Internal

- **Test coverage push.** Workspace event enums and dialog logic gained unit
  tests across the board: `BranchDialog`, `ReflogView`, `SubmoduleView`,
  `BisectView`, `Toolbar`, `ShortcutsHelp`, `SettingsView`, `RepoOpener`,
  `Workspace`, `StashBranchDialog`, `CreatePrDialog` (including PR JSON
  request/response parsing), `ConfirmDialog`, `BlameView`, `CommandPalette`
  (`CommandContext` / `PaletteCommand`), `CommitPanel` co-author trailer
  formatting, and fuzzy file-search ordering. Integration tests gained a
  merge-commit graph test and an ignored headless GPU smoke test, and were
  made robust to CI environments that lack a configured `init.defaultBranch`.

## [0.1.8] - 2026-04-28

### Added

- **Custom theme editor** (Ctrl+Shift+T / Alt+9): live color-picker UI for all
  theme fields with hex input and swatch preview. Edited themes are saved as
  JSON files to `~/.config/rgitui/themes/` and reloaded on next launch.
- **JSON theme serialization**: themes can be exported and re-imported as JSON.
  Built-in themes ship as embedded JSON; user themes are loaded from the config
  directory at startup.
- **Branch from stash**: a Branch button on each stash panel row lets you create
  a branch from any stash entry directly, without going through the command
  palette.

### Fixed

- **Theme editor black-on-save regression**: saving a theme no longer
  momentarily resets all colors to black; the editable state is properly
  resynced after save.
- **Theme editor startup popup**: opening the editor no longer flashes an empty
  or stale state on first render.
- **Invalid hex fallback in theme editor**: typing a partial hex value no longer
  silently snaps the swatch to black; the swatch holds the field's current theme
  color until a valid hex is entered.
- **Graph lane-0 gap**: lane 0 is now drawn continuously from the first
  side-branch curve-in to `main_tip`, preventing gaps when the newest commits
  are on side branches.
- **`is_merged_into_main` correctness**: merge detection now uses `merge_base`
  instead of `graph_descendant_of`, fixing false positives on non-linear
  histories.
- **Search output parser**: malformed `git grep` output no longer silently drops
  results; a simple-split fallback preserves partial matches.
- **Windows UNC paths (WSL2)**: repository paths beginning with
  `\\server\share\…` are rewritten to `//server/share/…` for libgit2
  compatibility. Extended-length (`\\?\`) and device (`\\.\`) prefixes are left
  unchanged.

## [0.1.7] - 2026-04-18

### Added

- **Dedicated Stashes panel** (Alt+8): lists every stash with its message and
  OID, with inline Apply, Pop, and Drop buttons. Dropping a stash prompts a
  confirmation dialog. A stash-count badge appears in the toolbar. The command
  palette also gains `Git: Create Branch from Stash`, visible when stashes
  exist.
- **Diff line-wrap toggle**: new "Wrap Long Lines in Diff" setting in the Diff
  settings card switches between wrapping and horizontal scrolling. Wrapping
  respects the text layouter so lines break correctly in all diff modes.
- **Diff horizontal scrollbar**: in no-wrap Unified mode, the whole list
  scrolls horizontally with a draggable scrollbar at the bottom. In Split and
  Three-way modes each column keeps its own horizontal scroll area so long
  lines no longer bleed across the column divider. The line-number gutter
  stays pinned in all modes.
- **Diff vertical scrollbar**: a draggable vertical scrollbar now sits next
  to the diff body in every mode.
- **Watch all worktrees** (General settings): when enabled, the filesystem
  watcher tracks every linked worktree, so external changes in any worktree
  trigger a refresh.

### Changed

- **Wrap-mode diff viewer is virtualized**: only the visible rows (plus a
  small overdraw buffer) are rendered per frame, and wrapped-line heights are
  measured once and cached. Large diffs stay responsive while scrolling with
  wrap enabled.
- **Stash detail summary**: stash entries in the detail panel now show a
  clean subject line. The `WIP on <branch>: <sha>` prefix is stripped, with
  graceful fallbacks to the branch name or full message for custom stash
  names.

### Fixed

- **Wrap mode no longer overlaps lines**: wrapped continuation lines used to
  paint on top of the row below because flex-shrink squeezed rows when total
  content exceeded the viewport. Wrapped text now correctly extends the row
  it belongs to.
- **Word-diff noise on reformatted hunks**: word-level highlighting paired
  deletion line *i* with addition line *i* regardless of whether the counts
  matched. On a reformat (e.g. inlining a closure body into a multi-line
  match block) the pairing lined up semantically unrelated rows and every
  coincidental token match produced a misleading highlight. Word-diff is now
  skipped when deletion and addition line counts differ, so reformats render
  as clean red/green blocks.
- **Command palette stale after stash operations**: after Apply / Pop / Drop,
  the palette's `has_stashes`, `has_changes`, and related predicates are
  rebuilt once the active tab finishes refreshing, so the next open reflects
  the actual repo state.
- **Commit graph lane artifacts with worktrees**: fixed a ghost lane-0
  column extending above `main_tip` when the newest commits were on side
  branches, a dangling stub on lane 1 at the main-tip row, and missing
  pass-through strokes across worktree virtual rows for merge-in lanes.
  Worktrees whose HEAD isn't in the visible commit list are now routed to
  orphan slots instead of being silently dropped.
- **Action button clipping in dialogs**: the Discard and Unstage buttons in
  the sidebar file list, and the action buttons in the Create PR dialog,
  were clipped against the right edge on Windows. Right padding now matches
  the rest of the dialog surface.

## [0.1.2] - 2026-04-09

### Added

- **macOS support**: Bundle embedded fonts (IBM Plex Sans, Lilex, JetBrains Mono)
  so text and icons render correctly on macOS. Ad-hoc code sign the .app bundle
  to prevent Gatekeeper "damaged" errors. Generate .icns app icon from PNGs
  during the Mac bundle step.
- **macOS CI**: Add `macos-14` to the CI test matrix alongside Linux and Windows.
- **Configurable commit limit**: New `commit_limit` setting (default 1000) lets
  users control how many commits are loaded per repo.

### Changed

- **Startup performance**: Repos now load during the splash animation instead of
  after it. Active tab refreshes first; inactive tabs load after it completes.
  Avatar disk cache loads on a background thread.
- **Commit walk uses git subprocess**: Replaced libgit2's `revwalk` with
  `git log` subprocess, leveraging commit-graph files for ~100x speedup on large
  repos (Linux kernel: 14.7s to 1.2s).
- **Two-phase commit loading**: First 100 commits load immediately so the graph
  appears fast, remaining commits load in the background.
- **Deferred commit metadata**: GPG signature checking and co-author parsing
  are skipped during the commit walk and computed on-demand when clicking a
  commit, reducing per-commit overhead.
- **Parallel status computation**: Working tree status now runs on a separate
  thread in parallel with stash enumeration and the commit walk.
- **Lightweight initial refresh**: Initial repo load skips ahead/behind
  computation for all branches; it runs in the background after the UI appears.
- **Diff computation**: Removed redundant `diff.stats()` call (~31% CPU savings)
  and intra-diff thread serialization overhead. Diff cache prewarming fires once
  per tab and only for the active tab initially.
- **Diff cache shared across workspace**: The LRU diff cache is now stored in
  `ViewCaches` and shared between project and graph subscriptions.
- **Selected commit priority**: On cache miss, the clicked commit's diff task is
  submitted to the thread pool before neighbor prefetch tasks to ensure it gets
  processed first.

### Fixed

- Resolved clippy warnings in bisect view and workspace events.
- Fixed unnecessary reference creation in events.rs and items-after-test-module
  ordering in bisect.rs.

## [0.1.0] - 2026-04-08

First public release. rgitui is a GPU-accelerated, multi-repo desktop Git
client built with [GPUI](https://github.com/zed-industries/zed). This release
establishes a feature-complete baseline for day-to-day use.

### Added

#### Core git operations
- Stage, unstage, and discard changes at file, hunk, and line granularity
- Commit and amend with a message editor, co-author support, and optional
  AI-generated commit messages (Gemini)
- Branch management: create, checkout, rename, delete, and switch from the
  sidebar or command palette
- Tag management: create annotated and lightweight tags, delete, and checkout
- Stash: save (with optional name), pop, apply, drop, and create branch from
  stash
- Remote operations: fetch, pull, push, and force push with multi-remote
  support and automatic upstream tracking
- Cherry-pick, revert, and reset (hard / soft / mixed)
- Merge with conflict detection and inline "accept ours / accept theirs"
  resolution
- Interactive rebase with pick / squash / reword / fixup / drop actions
- Bisect with start, good, bad, skip, and reset commands
- Worktrees: create, list, and switch
- Submodule initialization, update, and management
- Clean untracked files
- Undo stack for recent local git operations
- Crash recovery: workspace snapshots restored after unclean shutdown

#### Views
- Animated commit graph with lane-based coloring and Bezier-curve edges
- Unified, side-by-side, and three-way conflict diff modes with syntax
  highlighting via syntect
- Blame view with per-line author avatars
- File history view
- Reflog viewer
- Submodule panel
- Global search via `git grep`
- Commit graph search
- Detail panel with commit metadata, file list, and diff stats
- Issues and Pull Requests panels for GitHub repositories

#### UI
- Multi-repo tab bar with drag-resizable sidebar, detail, diff, and commit
  panels
- Toolbar with fetch, pull, push, branch, stash, create PR, refresh, settings,
  search, file explorer, and terminal actions
- Status bar showing branch, ahead/behind counts, staged/unstaged/stash
  counts, repository path, and active operation status
- Command palette (Ctrl+P) with context-aware commands
- Keyboard shortcuts help overlay
- Animated splash screen with skip-on-input
- Catppuccin Mocha (default), Catppuccin Latte, and One Dark themes
- JSON theme loader for user themes
- Toast notifications and confirmation dialogs for destructive actions

#### Integrations
- GitHub device-flow authentication
- Create pull request flow
- Issues and PRs fetched via GitHub API with 60-second TTL caching
- AI commit message generation via Google Gemini (optional)
- Filesystem watcher for external repo changes

#### Platform support
- Windows x86_64 zip archive and Inno Setup installer (adds rgitui to PATH
  optionally, integrates with Add/Remove Programs)
- Linux x86_64 AppImage and tarball
- macOS x86_64 and aarch64 (Apple Silicon) DMG

#### Performance
- Pre-computed trigonometric tables for commit graph edge rendering
- Per-frame memoization of `Utc::now()` for relative timestamps
- LRU caching for styled diff rows, blame, file history, and avatars
- Parallelized diff stat batching and stash / worktree enumeration
- Background git operations via GPUI's background executor to keep the UI
  thread responsive
- Diff prefetching (±25 commits, 200-entry cache) for instant navigation

#### Developer experience
- CI pipeline for Windows and Linux running fmt, clippy, tests, and release
  builds
- Automated release workflow that builds Windows (zip + installer), Linux
  (AppImage + tarball), macOS (x86_64 + aarch64 DMG), computes SHA256 sums,
  and attaches release notes from this CHANGELOG
- Background update checker that notifies when a newer release is available;
  can be disabled in Settings

### Known limitations

- Windows and macOS binaries are not yet code-signed, so SmartScreen and
  Gatekeeper will warn on first run. Choose "Run anyway" / right-click → Open
  to launch. Signing is tracked for a future release.
- Updates are announced in-app but not applied automatically; follow the link
  in the notification to download the new version.
- Only x86_64 Windows and Linux, and x86_64/aarch64 macOS are built by CI.
  Other architectures can be compiled locally with `cargo build --release`.

[Unreleased]: https://github.com/noahbclarkson/rgitui/compare/v0.6.1...HEAD
[0.6.1]: https://github.com/noahbclarkson/rgitui/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/noahbclarkson/rgitui/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/noahbclarkson/rgitui/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/noahbclarkson/rgitui/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/noahbclarkson/rgitui/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/noahbclarkson/rgitui/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/noahbclarkson/rgitui/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/noahbclarkson/rgitui/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/noahbclarkson/rgitui/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/noahbclarkson/rgitui/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/noahbclarkson/rgitui/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/noahbclarkson/rgitui/compare/v0.1.8...v0.2.0
[0.1.8]: https://github.com/noahbclarkson/rgitui/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/noahbclarkson/rgitui/compare/v0.1.6...v0.1.7
[0.1.2]: https://github.com/noahbclarkson/rgitui/compare/v0.1.0...v0.1.2
[0.1.0]: https://github.com/noahbclarkson/rgitui/releases/tag/v0.1.0
