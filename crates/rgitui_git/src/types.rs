use chrono::{DateTime, Utc};
use rgitui_i18n::{msg, Message};
pub use rgitui_settings::{PullDiverged, PullLocalChanges};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A single line from a global content search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    /// Absolute path to the file containing the match.
    pub path: PathBuf,
    /// 1-based line number within the file.
    pub line_number: usize,
    /// Full text of the matching line.
    pub content: String,
}

/// What a global content search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub matches: Vec<SearchResult>,
    /// Whether the search stopped at its match limit, so that more matches
    /// exist than are listed.
    pub truncated: bool,
    /// How many files matched on more lines than are listed for them.
    pub capped_files: usize,
}

/// Information about a Git signature (author or committer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub name: String,
    pub email: String,
}

/// A reference label attached to a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefLabel {
    Head,
    LocalBranch(String),
    RemoteBranch(String),
    Tag(String),
}

impl RefLabel {
    pub fn display_name(&self) -> &str {
        match self {
            RefLabel::Head => "HEAD",
            RefLabel::LocalBranch(name) => name,
            RefLabel::RemoteBranch(name) => name,
            RefLabel::Tag(name) => name,
        }
    }
}

/// A ref label prepared for compact UI display. A local branch absorbs matching
/// remote-tracking refs so `topic` and `origin/topic` can be shown as one chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactRefLabel {
    pub label: RefLabel,
    pub remotes: Vec<String>,
}

/// Combine a local branch with remote-tracking refs that point at the same
/// commit and have the same branch path after the remote name.
pub fn compact_ref_labels(refs: &[RefLabel]) -> Vec<CompactRefLabel> {
    let local_names: std::collections::HashSet<&str> = refs
        .iter()
        .filter_map(|label| match label {
            RefLabel::LocalBranch(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut remotes_by_local: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();

    for label in refs {
        let RefLabel::RemoteBranch(name) = label else {
            continue;
        };
        let Some((remote, branch_path)) = name.split_once('/') else {
            continue;
        };
        if local_names.contains(branch_path) {
            remotes_by_local
                .entry(branch_path)
                .or_default()
                .push(remote.to_string());
        }
    }

    refs.iter()
        .filter_map(|label| match label {
            RefLabel::RemoteBranch(name) => {
                let paired = name
                    .split_once('/')
                    .is_some_and(|(_, branch_path)| local_names.contains(branch_path));
                (!paired).then(|| CompactRefLabel {
                    label: label.clone(),
                    remotes: Vec::new(),
                })
            }
            RefLabel::LocalBranch(name) => Some(CompactRefLabel {
                label: label.clone(),
                remotes: remotes_by_local.remove(name.as_str()).unwrap_or_default(),
            }),
            _ => Some(CompactRefLabel {
                label: label.clone(),
                remotes: Vec::new(),
            }),
        })
        .collect()
}

/// What checking out a commit from the graph should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitCheckout {
    /// The checked-out branch already points at the commit.
    AlreadyCheckedOut(String),
    /// A local branch points at the commit; checking it out keeps HEAD on a
    /// branch.
    Branch(String),
    /// No local branch points at the commit, so HEAD detaches there.
    Detached,
}

/// Decides what activating a commit with `refs` checks out while `head_branch`
/// is checked out (`None` when HEAD is detached).
///
/// Detaching at a commit a branch already names only strands the user off that
/// branch, so a local branch is preferred, and the one already checked out
/// before any other. Tags and remote-tracking branches still detach, as they do
/// in git.
pub fn commit_checkout(refs: &[RefLabel], head_branch: Option<&str>) -> CommitCheckout {
    let local_branches = || {
        refs.iter().filter_map(|label| match label {
            RefLabel::LocalBranch(name) => Some(name.as_str()),
            _ => None,
        })
    };
    if let Some(current) = local_branches().find(|name| Some(*name) == head_branch) {
        return CommitCheckout::AlreadyCheckedOut(current.to_owned());
    }
    local_branches()
        .next()
        .map_or(CommitCheckout::Detached, |branch| {
            CommitCheckout::Branch(branch.to_owned())
        })
}

/// Something HEAD can be moved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutTarget {
    /// A local branch, or a remote-tracking one (`origin/main`) to create a
    /// local branch for.
    Branch(String),
    /// A commit, with HEAD detached at it.
    Commit(git2::Oid),
    /// A tag's commit, with HEAD detached at it.
    Tag(String),
}

impl CheckoutTarget {
    /// The branch or tag name, or the commit's short id.
    pub fn label(&self) -> String {
        match self {
            CheckoutTarget::Branch(name) | CheckoutTarget::Tag(name) => name.clone(),
            CheckoutTarget::Commit(oid) => format!("{oid:.7}"),
        }
    }
}

/// Information about a single commit.
#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub oid: git2::Oid,
    pub short_id: String,
    pub summary: String,
    pub message: String,
    pub author: Signature,
    pub committer: Signature,
    pub co_authors: Vec<Signature>,
    pub time: DateTime<Utc>,
    pub parent_oids: Vec<git2::Oid>,
    pub refs: Vec<RefLabel>,
    /// Whether this commit has a GPG signature (gpgsig header present).
    pub is_signed: bool,
}

/// Information about a branch.
#[derive(Debug, Clone, PartialEq)]
pub struct BranchInfo {
    pub name: String,
    pub is_head: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    /// Commits this branch has that its upstream does not. `None` until the
    /// walk that computes it has run — which is a different thing from `Some(0)`,
    /// "level with upstream", and conflating the two is how a pushed branch
    /// keeps reporting the count it had before the push.
    pub ahead: Option<usize>,
    /// Commits the upstream has that this branch does not. See [`BranchInfo::ahead`].
    pub behind: Option<usize>,
    pub tip_oid: Option<git2::Oid>,
    /// Author email of the tip commit — used to filter "My Branches".
    pub author_email: Option<String>,
    /// Unix timestamp of the tip commit, if available.
    pub last_commit_time: Option<i64>,
    /// Whether this branch is merged into the default branch (main/master).
    /// None = not yet computed, Some(false) = checked and not merged, Some(true) = merged.
    pub is_merged_into_main: Option<bool>,
    /// Whether this local branch is merged into the currently checked-out branch.
    pub is_merged_into_head: Option<bool>,
}

impl BranchInfo {
    /// Commits ahead of upstream, treating "not computed yet" as none.
    ///
    /// For display only. Anything deciding whether the value is *known* — a
    /// cache carrying state forward, a filter asserting divergence — must look
    /// at the [`Option`] itself, or it will read a pending walk as a result.
    pub fn ahead_count(&self) -> usize {
        self.ahead.unwrap_or(0)
    }

    /// Commits behind upstream. See [`BranchInfo::ahead_count`].
    pub fn behind_count(&self) -> usize {
        self.behind.unwrap_or(0)
    }

    /// Whether the ahead/behind walk has produced an answer for this branch.
    pub fn has_ahead_behind(&self) -> bool {
        self.ahead.is_some() || self.behind.is_some()
    }
}

/// Information about a tag.
#[derive(Debug, Clone, PartialEq)]
pub struct TagInfo {
    pub name: String,
    pub oid: git2::Oid,
    pub message: Option<String>,
}

/// Information about a remote.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteInfo {
    pub name: String,
    pub url: Option<String>,
    pub push_url: Option<String>,
}

/// Where a push sends a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushTarget {
    pub remote: String,
    /// The branch on the remote.
    pub branch: String,
    /// The push also makes the branch track its target: it has no upstream
    /// yet, or one with a different name.
    pub set_upstream: bool,
}

/// Information about a worktree attached to this repository.
#[derive(Debug, Clone, PartialEq)]
pub struct WorktreeInfo {
    /// The worktree name (directory name or custom name).
    pub name: String,
    /// Absolute path to the worktree working directory.
    pub path: PathBuf,
    /// Whether the worktree is locked (e.g. by a running operation).
    pub is_locked: bool,
    /// Whether this is the worktree the open `Repository` handle points at —
    /// i.e. the one rgitui was launched on. That is the main checkout only when
    /// rgitui was opened on the main repository; opening a linked worktree
    /// directly makes *it* the current one.
    pub is_current: bool,
    /// The branch currently checked out in this worktree. `None` when HEAD is
    /// detached — git2's `shorthand()` reports a short OID in that case, which
    /// must not be rendered as a branch name.
    pub branch: Option<String>,
    /// Whether this worktree's HEAD is detached.
    pub head_detached: bool,
    /// OID of the HEAD commit in this worktree.
    pub head_oid: Option<git2::Oid>,
    /// Cached pending-change status for this worktree, if available. Shared
    /// with the refresh cache and the project's own status, never copied.
    pub status: Option<std::sync::Arc<WorkingTreeStatus>>,
    /// Whether this checkout is mid-merge, mid-rebase, mid-cherry-pick and so
    /// on. Each worktree keeps its own — `MERGE_HEAD` for a linked worktree
    /// lives under `.git/worktrees/<name>/`, so asking the main repository
    /// about it always answers `Clean`.
    pub state: RepoState,
    /// When a file in this checkout was last edited, in Unix seconds: its
    /// status's [`WorkingTreeStatus::last_modified`].
    pub last_modified: Option<i64>,
    /// The registry lists this worktree but its directory is gone, as after
    /// deleting it by hand. `git worktree prune` forgets it.
    pub is_missing: bool,
}

/// Information about a stash entry.
#[derive(Debug, Clone, PartialEq)]
pub struct StashEntry {
    pub index: usize,
    pub message: String,
    pub oid: git2::Oid,
    /// When it was made, as a Unix timestamp.
    pub time: Option<i64>,
}

impl StashEntry {
    /// The stash's message without the "On main:" git puts before it. A stash
    /// saved without a message is named after the commit it was made on, as
    /// `WIP: <subject>`.
    pub fn name(&self) -> String {
        let line = self.message.lines().next().unwrap_or_default().trim();
        let name = match split_stash_message(line) {
            Some((_, rest, false)) => rest.to_string(),
            Some((_, rest, true)) => {
                let subject = match rest.split_once(' ') {
                    Some((id, subject)) if id.chars().all(|c| c.is_ascii_hexdigit()) => subject,
                    _ => rest,
                };
                format!("WIP: {}", subject.trim())
            }
            None => line.to_string(),
        };
        if name.is_empty() {
            format!("stash@{{{}}}", self.index)
        } else {
            name
        }
    }

    /// The branch the stash was made on; `None` when HEAD was detached or the
    /// message does not say.
    pub fn branch(&self) -> Option<&str> {
        let (branch, _, _) = split_stash_message(self.message.lines().next()?.trim())?;
        (branch != "(no branch)").then_some(branch)
    }
}

/// Splits git's "On <branch>: <message>" and "WIP on <branch>: <id> <subject>"
/// into the branch, the rest, and whether it is the second.
fn split_stash_message(line: &str) -> Option<(&str, &str, bool)> {
    let (rest, unnamed) = match line.strip_prefix("WIP on ") {
        Some(rest) => (rest, true),
        None => (line.strip_prefix("On ")?, false),
    };
    let (branch, rest) = rest.split_once(": ")?;
    // A branch name has no spaces, so this is a message that starts with "On".
    if branch.contains(' ') && branch != "(no branch)" {
        return None;
    }
    Some((branch, rest.trim(), unnamed))
}

/// Status of a file in the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChange,
    Untracked,
    Conflicted,
}

impl FileChangeKind {
    pub fn short_code(&self) -> &'static str {
        match self {
            FileChangeKind::Added => "A",
            FileChangeKind::Modified => "M",
            FileChangeKind::Deleted => "D",
            FileChangeKind::Renamed => "R",
            FileChangeKind::Copied => "C",
            FileChangeKind::TypeChange => "T",
            FileChangeKind::Untracked => "?",
            FileChangeKind::Conflicted => "!",
        }
    }
}

/// A file change in the working tree or staging area.
#[derive(Debug, Clone, PartialEq)]
pub struct FileStatus {
    pub path: PathBuf,
    pub kind: FileChangeKind,
    pub old_path: Option<PathBuf>,
    /// Number of lines added in this file change.
    pub additions: usize,
    /// Number of lines deleted in this file change.
    pub deletions: usize,
}

/// Summary of all working tree changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkingTreeStatus {
    pub staged: Vec<FileStatus>,
    pub unstaged: Vec<FileStatus>,
    /// Newest modification time, in Unix seconds, among the changed files
    /// that exist on disk, from at most [`LAST_MODIFIED_SAMPLE`] of them.
    /// `None` for a clean checkout or one whose changed files are all gone.
    pub last_modified: Option<i64>,
}

/// What a checkout's uncommitted changes add up to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChangeSummary {
    /// Distinct paths with a staged or unstaged change.
    pub files: usize,
    /// Lines added and removed, staged and unstaged together. Zero unless
    /// line counts are being computed (the `show_change_line_stats` setting).
    pub additions: usize,
    pub deletions: usize,
    /// Files with unresolved conflicts.
    pub conflicted: usize,
}

impl WorkingTreeStatus {
    /// The changes summed over the staged and unstaged lists, a file changed
    /// in both counted once.
    pub fn summary(&self) -> ChangeSummary {
        let mut paths: Vec<&std::path::Path> = self
            .staged
            .iter()
            .chain(&self.unstaged)
            .map(|file| file.path.as_path())
            .collect();
        paths.sort_unstable();
        paths.dedup();
        let lines = |files: &[FileStatus]| {
            files.iter().fold((0, 0), |(added, removed), file| {
                (added + file.additions, removed + file.deletions)
            })
        };
        let (staged_added, staged_removed) = lines(&self.staged);
        let (unstaged_added, unstaged_removed) = lines(&self.unstaged);
        ChangeSummary {
            files: paths.len(),
            additions: staged_added + unstaged_added,
            deletions: staged_removed + unstaged_removed,
            conflicted: self
                .unstaged
                .iter()
                .filter(|file| file.kind == FileChangeKind::Conflicted)
                .count(),
        }
    }
}

/// How many changed files the status pass stats for
/// [`WorkingTreeStatus::last_modified`]. A checkout with thousands of new
/// files would otherwise pay a `stat` per file on every walk.
pub const LAST_MODIFIED_SAMPLE: usize = 200;

/// A hunk in a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// A single line in a diff hunk.
///
/// The text of a context, added or deleted line is the line as git gives it,
/// terminator included, so a change to trailing whitespace or to the line
/// ending is part of the line; [`DiffLine::content`] and
/// [`DiffLine::ending`] read the two apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Context(String),
    Addition(String),
    Deletion(String),
    /// git's "\ No newline at end of file": the line before this one is the
    /// last of its version and has no terminator.
    NoNewline,
}

/// How a line of a diff ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineEnding {
    /// `\n`.
    Lf,
    /// `\r\n`.
    CrLf,
    /// The last line of a file that does not end in a newline.
    None,
}

impl DiffLine {
    /// The line as git gives it, terminator included; `None` for the
    /// no-newline marker, which is not a line of either version.
    pub fn raw(&self) -> Option<&str> {
        match self {
            DiffLine::Context(text) | DiffLine::Addition(text) | DiffLine::Deletion(text) => {
                Some(text)
            }
            DiffLine::NoNewline => None,
        }
    }

    /// The line without its terminator, every other character kept.
    pub fn content(&self) -> &str {
        self.raw().map_or("", |raw| split_line_ending(raw).0)
    }

    /// How the line ends.
    pub fn ending(&self) -> LineEnding {
        self.raw()
            .map_or(LineEnding::None, |raw| split_line_ending(raw).1)
    }
}

/// `line` without its terminator, and the terminator it had.
pub fn split_line_ending(line: &str) -> (&str, LineEnding) {
    match line.strip_suffix('\n') {
        Some(rest) => match rest.strip_suffix('\r') {
            Some(content) => (content, LineEnding::CrLf),
            None => (rest, LineEnding::Lf),
        },
        None => (line, LineEnding::None),
    }
}

/// A complete file diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: PathBuf,
    /// Where the file was before, when the change renamed or copied it.
    pub old_path: Option<PathBuf>,
    pub hunks: Vec<DiffHunk>,
    pub additions: usize,
    pub deletions: usize,
    pub kind: FileChangeKind,
    /// The diff is of a merge commit, taken against its first parent only.
    pub against_first_parent: bool,
}

impl FileDiff {
    /// Roughly what the diff holds on the heap: its lines' text and the
    /// vectors and strings around them. Cheap enough to weigh a cache entry
    /// with, and close enough to bound one in bytes.
    pub fn approx_heap_bytes(&self) -> usize {
        let hunks: usize = self
            .hunks
            .iter()
            .map(|hunk| {
                let lines: usize = hunk
                    .lines
                    .iter()
                    .map(|line| match line {
                        DiffLine::Context(text)
                        | DiffLine::Addition(text)
                        | DiffLine::Deletion(text) => text.capacity(),
                        DiffLine::NoNewline => 0,
                    })
                    .sum();
                hunk.header.capacity()
                    + hunk.lines.capacity() * std::mem::size_of::<DiffLine>()
                    + lines
            })
            .sum();
        std::mem::size_of::<Self>()
            + self.path.as_os_str().len()
            + self
                .old_path
                .as_ref()
                .map_or(0, |path| path.as_os_str().len())
            + self.hunks.capacity() * std::mem::size_of::<DiffHunk>()
            + hunks
    }
}

/// A complete commit diff (all files).
///
/// Files are shared: the viewer shows a file by holding the same `Arc`, so
/// selecting a commit copies no lines.
#[derive(Debug, Clone)]
pub struct CommitDiff {
    pub files: Vec<std::sync::Arc<FileDiff>>,
    pub total_additions: usize,
    pub total_deletions: usize,
}

impl CommitDiff {
    /// Roughly what the diff holds on the heap; see
    /// [`FileDiff::approx_heap_bytes`].
    pub fn approx_heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.files.capacity() * std::mem::size_of::<std::sync::Arc<FileDiff>>()
            + self
                .files
                .iter()
                .map(|file| file.approx_heap_bytes())
                .sum::<usize>()
    }
}

/// One lossless section of Git's three-way merge result.
///
/// Bytes are retained rather than converted to lines here so CRLF, invalid
/// UTF-8 and a missing final newline survive a round-trip through the conflict
/// resolver. Text conversion is a presentation concern in `rgitui_diff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeSection {
    /// Content Git merged without user input.
    Resolved(Vec<u8>),
    /// A section for which Git needs an explicit result.
    Conflict {
        ancestor: Vec<u8>,
        ours: Vec<u8>,
        theirs: Vec<u8>,
    },
}

/// The kind, bytes and Git-relevant permissions of a conflicted worktree path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictWorktreeSnapshot {
    Missing,
    Regular {
        bytes: Vec<u8>,
        executable: Option<bool>,
        readonly: bool,
    },
    Symlink {
        target: Vec<u8>,
    },
    Other,
}

impl ConflictWorktreeSnapshot {
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Regular { bytes, .. } => Some(bytes),
            Self::Symlink { target } => Some(target),
            Self::Missing | Self::Other => None,
        }
    }
}

/// The index and working-tree state the resolver was built from.
///
/// Resolution compares this snapshot with the repository again immediately
/// before writing. That prevents an old view from overwriting edits or a newer
/// merge state that appeared while it was open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSnapshot {
    pub ancestor_oid: Option<git2::Oid>,
    pub ancestor_mode: Option<u32>,
    pub ours_oid: Option<git2::Oid>,
    pub ours_mode: Option<u32>,
    pub theirs_oid: Option<git2::Oid>,
    pub theirs_mode: Option<u32>,
    pub worktree: ConflictWorktreeSnapshot,
}

/// A merge-aware conflict model for one unmerged index entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreeWayFileDiff {
    pub path: PathBuf,
    pub sections: Vec<MergeSection>,
    pub snapshot: ConflictSnapshot,
    pub ancestor_exists: bool,
    pub ours_exists: bool,
    pub theirs_exists: bool,
    /// True when at least one side cannot be represented safely as UTF-8 text.
    pub is_binary: bool,
    /// True for symlinks, submodules and other entries that cannot use the text
    /// result composer. Whole-side resolution remains available for them.
    pub is_special_file: bool,
    /// File mode selected by libgit2 for an assembled text result.
    pub result_mode: u32,
    /// What the two sides are called.
    pub sides: ConflictSides,
}

/// Where one side of a conflict came from, as far as it is known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictSide {
    /// The branch the side is on.
    pub name: Option<String>,
    pub oid: Option<git2::Oid>,
}

/// Where the current ("ours") and incoming ("theirs") sides of a conflict came
/// from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictSides {
    pub current: ConflictSide,
    pub incoming: ConflictSide,
}

impl ThreeWayFileDiff {
    pub fn conflict_count(&self) -> usize {
        self.sections
            .iter()
            .filter(|section| matches!(section, MergeSection::Conflict { .. }))
            .count()
    }

    pub fn supports_text_resolution(&self) -> bool {
        !self.is_binary && !self.is_special_file && self.ours_exists && self.theirs_exists
    }
}

/// The current state of the repository (normal, mid-merge, mid-rebase, etc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoState {
    Clean,
    Merge,
    Revert,
    RevertSequence,
    CherryPick,
    CherryPickSequence,
    Bisect,
    Rebase,
    RebaseInteractive,
    RebaseMerge,
    ApplyMailbox,
    ApplyMailboxOrRebase,
}

impl RepoState {
    /// Convert from git2::RepositoryState.
    pub fn from_git2(state: git2::RepositoryState) -> Self {
        match state {
            git2::RepositoryState::Clean => RepoState::Clean,
            git2::RepositoryState::Merge => RepoState::Merge,
            git2::RepositoryState::Revert => RepoState::Revert,
            git2::RepositoryState::RevertSequence => RepoState::RevertSequence,
            git2::RepositoryState::CherryPick => RepoState::CherryPick,
            git2::RepositoryState::CherryPickSequence => RepoState::CherryPickSequence,
            git2::RepositoryState::Bisect => RepoState::Bisect,
            git2::RepositoryState::Rebase => RepoState::Rebase,
            git2::RepositoryState::RebaseInteractive => RepoState::RebaseInteractive,
            git2::RepositoryState::RebaseMerge => RepoState::RebaseMerge,
            git2::RepositoryState::ApplyMailbox => RepoState::ApplyMailbox,
            git2::RepositoryState::ApplyMailboxOrRebase => RepoState::ApplyMailboxOrRebase,
        }
    }

    pub fn is_clean(&self) -> bool {
        matches!(self, RepoState::Clean)
    }

    /// The `git` subcommand whose `--continue` carries this state forward, or
    /// `None` for the states that have no continuation. A clean repository has
    /// nothing to continue, and a bisect advances by marking the checked-out
    /// commit good or bad rather than by continuing.
    pub fn continue_subcommand(&self) -> Option<&'static str> {
        match self {
            RepoState::Merge => Some("merge"),
            RepoState::Revert | RepoState::RevertSequence => Some("revert"),
            RepoState::CherryPick | RepoState::CherryPickSequence => Some("cherry-pick"),
            RepoState::Rebase | RepoState::RebaseInteractive | RepoState::RebaseMerge => {
                Some("rebase")
            }
            RepoState::ApplyMailbox | RepoState::ApplyMailboxOrRebase => Some("am"),
            RepoState::Clean | RepoState::Bisect => None,
        }
    }

    /// The `git` subcommand whose `--skip` leaves out the commit this state is
    /// stopped at and carries on with the rest, or `None` where there is no
    /// rest: a merge, or a single cherry-pick or revert, which is skipped by
    /// aborting it.
    pub fn skip_subcommand(&self) -> Option<&'static str> {
        match self {
            RepoState::Merge | RepoState::Revert | RepoState::CherryPick => None,
            _ => self.continue_subcommand(),
        }
    }

    /// The operation kind this state belongs to, so continuing or aborting it
    /// is reported under the same kind that started it.
    pub fn operation_kind(&self) -> GitOperationKind {
        match self {
            RepoState::Revert | RepoState::RevertSequence => GitOperationKind::Revert,
            RepoState::CherryPick | RepoState::CherryPickSequence => GitOperationKind::CherryPick,
            RepoState::Rebase | RepoState::RebaseInteractive | RepoState::RebaseMerge => {
                GitOperationKind::Rebase
            }
            RepoState::Bisect => GitOperationKind::Bisect,
            RepoState::Clean
            | RepoState::Merge
            | RepoState::ApplyMailbox
            | RepoState::ApplyMailboxOrRebase => GitOperationKind::Merge,
        }
    }

    /// The state as a label: "Merging", "Rebasing".
    pub fn label(&self) -> Message {
        match self {
            RepoState::Clean => msg!("git.state.clean"),
            RepoState::Merge => msg!("git.state.merging"),
            RepoState::Revert => msg!("git.state.reverting"),
            RepoState::RevertSequence => msg!("git.state.reverting"),
            RepoState::CherryPick => msg!("git.state.cherry_picking"),
            RepoState::CherryPickSequence => msg!("git.state.cherry_picking"),
            RepoState::Bisect => msg!("git.state.bisecting"),
            RepoState::Rebase => msg!("git.state.rebasing"),
            // Also what a plain `git rebase` leaves behind when it stops.
            RepoState::RebaseInteractive => msg!("git.state.rebasing"),
            RepoState::RebaseMerge => msg!("git.state.rebasing"),
            RepoState::ApplyMailbox => msg!("git.state.applying_patches"),
            RepoState::ApplyMailboxOrRebase => msg!("git.state.applying_patches"),
        }
    }

    /// The operation in progress as a noun inside a sentence: "Aborting merge…".
    pub fn operation(&self) -> Message {
        match self {
            RepoState::Clean => msg!("git.state_operation.none"),
            RepoState::Merge => msg!("git.state_operation.merge"),
            RepoState::Revert => msg!("git.state_operation.revert"),
            RepoState::RevertSequence => msg!("git.state_operation.revert"),
            RepoState::CherryPick => msg!("git.state_operation.cherry_pick"),
            RepoState::CherryPickSequence => msg!("git.state_operation.cherry_pick"),
            RepoState::Bisect => msg!("git.state_operation.bisect"),
            RepoState::Rebase => msg!("git.state_operation.rebase"),
            RepoState::RebaseInteractive => msg!("git.state_operation.rebase"),
            RepoState::RebaseMerge => msg!("git.state_operation.rebase"),
            RepoState::ApplyMailbox => msg!("git.state_operation.patch_application"),
            RepoState::ApplyMailboxOrRebase => msg!("git.state_operation.patch_application"),
        }
    }
}

/// The action to perform on a commit during interactive rebase.
#[derive(Debug, Clone)]
pub enum RebaseEntryAction {
    Pick,
    /// Give the commit this subject, keeping the rest of its message.
    Reword(String),
    /// Replace the commit's entire message with this one.
    RewordMessage(String),
    Squash,
    Fixup,
    Drop,
}

/// A single entry in an interactive rebase plan.
#[derive(Debug, Clone)]
pub struct RebasePlanEntry {
    pub oid: String,
    pub message: String,
    pub action: RebaseEntryAction,
}

/// What a reset does with the changes between HEAD and the commit it goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// Leave them staged.
    Soft,
    /// Leave them in the working tree, unstaged.
    Mixed,
    /// Discard them, and every uncommitted change to a tracked file.
    Hard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOperationKind {
    Fetch,
    Pull,
    Push,
    /// A push with `--force`. Kept apart from [`GitOperationKind::Push`] so a
    /// retry repeats the push the user confirmed rather than a plain one.
    ForcePush,
    Checkout,
    Merge,
    CherryPick,
    Revert,
    Reset,
    RemoveRemote,
    Commit,
    Stage,
    Unstage,
    Stash,
    Branch,
    Tag,
    Discard,
    /// Adding a path to `.gitignore`.
    Ignore,
    Rebase,
    Bisect,
    Worktree,
    Submodule,
    ResolveConflict,
    Clean,
    Clone,
    /// Writing diff content from another revision into the working tree.
    ApplyToWorktree,
    /// Removing diff content from another revision out of the working tree.
    RevertInWorktree,
    /// Taking back an earlier operation.
    Undo,
}

impl GitOperationKind {
    pub fn push(force: bool) -> Self {
        if force {
            GitOperationKind::ForcePush
        } else {
            GitOperationKind::Push
        }
    }

    pub fn is_push(&self) -> bool {
        matches!(self, GitOperationKind::Push | GitOperationKind::ForcePush)
    }

    /// Whether this operation succeeding settles an earlier failure of
    /// `failed`. Either kind of push publishes the branch, so either one
    /// settles a failed push.
    pub fn settles(&self, failed: GitOperationKind) -> bool {
        *self == failed || (self.is_push() && failed.is_push())
    }

    /// The operation's name, used as a label and inside other messages
    /// ("Checkout requires a clean working tree").
    pub fn name(&self) -> Message {
        match self {
            GitOperationKind::Fetch => msg!("git.operation.fetch"),
            GitOperationKind::Pull => msg!("git.operation.pull"),
            GitOperationKind::Push => msg!("git.operation.push"),
            GitOperationKind::ForcePush => msg!("git.operation.force_push"),
            GitOperationKind::Checkout => msg!("git.operation.checkout"),
            GitOperationKind::Merge => msg!("git.operation.merge"),
            GitOperationKind::CherryPick => msg!("git.operation.cherry_pick"),
            GitOperationKind::Revert => msg!("git.operation.revert"),
            GitOperationKind::Reset => msg!("git.operation.reset"),
            GitOperationKind::RemoveRemote => msg!("git.operation.remove_remote"),
            GitOperationKind::Commit => msg!("git.operation.commit"),
            GitOperationKind::Stage => msg!("git.operation.stage"),
            GitOperationKind::Unstage => msg!("git.operation.unstage"),
            GitOperationKind::Stash => msg!("git.operation.stash"),
            GitOperationKind::Branch => msg!("git.operation.branch"),
            GitOperationKind::Tag => msg!("git.operation.tag"),
            GitOperationKind::Discard => msg!("git.operation.discard"),
            GitOperationKind::Ignore => msg!("git.operation.ignore"),
            GitOperationKind::Rebase => msg!("git.operation.rebase"),
            GitOperationKind::Bisect => msg!("git.operation.bisect"),
            GitOperationKind::Worktree => msg!("git.operation.worktree"),
            GitOperationKind::Submodule => msg!("git.operation.submodule"),
            GitOperationKind::ResolveConflict => msg!("git.operation.resolve_conflict"),
            GitOperationKind::Clean => msg!("git.operation.clean"),
            GitOperationKind::Clone => msg!("git.operation.clone"),
            GitOperationKind::ApplyToWorktree => msg!("git.operation.apply_to_worktree"),
            GitOperationKind::RevertInWorktree => msg!("git.operation.revert_in_worktree"),
            GitOperationKind::Undo => msg!("git.operation.undo"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitOperationState {
    Running,
    Succeeded,
    Failed,
    /// Stopped by the user before it finished.
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct GitOperationUpdate {
    pub id: u64,
    pub kind: GitOperationKind,
    pub state: GitOperationState,
    /// What is happening or happened, translated where it is shown.
    pub summary: Message,
    /// The failure's cause, or output worth showing on success.
    pub details: Option<Message>,
    pub remote_name: Option<String>,
    pub branch_name: Option<String>,
    /// The checkout the operation ran in, for the operations that record one.
    ///
    /// Retrying has to go back to where it failed. Resolving that at retry time
    /// from whatever is being inspected then is wrong as soon as the failure
    /// arrives after the user has moved on — which for a network operation,
    /// where the failure is a timeout or a rejected push, is the normal case.
    pub worktree_path: Option<std::path::PathBuf>,
    pub retryable: bool,
    /// Set on the updates that finish a pull; `None` for everything else.
    pub pull: Option<PullAttempt>,
    /// Why a failed operation failed, when the workspace can offer a way
    /// forward for it.
    pub failure: Option<crate::OperationFailure>,
}

/// How a pull treats the cases it cannot just fast-forward through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PullOptions {
    /// What to do about uncommitted changes.
    pub local_changes: PullLocalChanges,
    /// What to do when both sides have new commits.
    pub diverged: PullDiverged,
}

/// How a finished pull was asked to run, and whether uncommitted changes are
/// what stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PullAttempt {
    /// What the pull was run with, so that one the user ran with autostash or
    /// chose to rebase is not retried without.
    pub options: PullOptions,
    /// The pull was refused because of uncommitted changes to tracked files
    /// and for no other reason, so the same pull with autostash gets past it.
    pub blocked_by_local_changes: bool,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_stash_is_named_by_its_message_or_the_commit_it_was_made_on() {
        let stash = |message: &str| StashEntry {
            index: 2,
            message: message.into(),
            oid: git2::Oid::ZERO_SHA1,
            time: None,
        };
        let named = stash("On feature/login: try a different epoch");
        assert_eq!(named.name(), "try a different epoch");
        assert_eq!(named.branch(), Some("feature/login"));

        let unnamed = stash("WIP on main: 104db9e chore: vendor lib");
        assert_eq!(unnamed.name(), "WIP: chore: vendor lib");
        assert_eq!(unnamed.branch(), Some("main"));

        let detached = stash("WIP on (no branch): 104db9e chore: vendor lib");
        assert_eq!(detached.name(), "WIP: chore: vendor lib");
        assert_eq!(detached.branch(), None);

        let own_words = stash("On second thought: keep this");
        assert_eq!(own_words.name(), "On second thought: keep this");
        assert_eq!(own_words.branch(), None);

        assert_eq!(stash("autostash").name(), "autostash");
        assert_eq!(stash("").name(), "stash@{2}");
    }

    #[test]
    fn a_change_summary_counts_each_file_once_and_adds_its_lines() {
        use super::{ChangeSummary, FileChangeKind, FileStatus, WorkingTreeStatus};
        let file = |path: &str, kind, additions, deletions| FileStatus {
            path: path.into(),
            kind,
            old_path: None,
            additions,
            deletions,
        };
        let status = WorkingTreeStatus {
            staged: vec![file("a.rs", FileChangeKind::Modified, 3, 1)],
            unstaged: vec![
                file("a.rs", FileChangeKind::Modified, 2, 0),
                file("b.rs", FileChangeKind::Untracked, 0, 0),
                file("c.rs", FileChangeKind::Conflicted, 0, 0),
            ],
            last_modified: None,
        };
        assert_eq!(
            status.summary(),
            ChangeSummary {
                files: 3,
                additions: 5,
                deletions: 1,
                conflicted: 1,
            }
        );
        assert_eq!(
            WorkingTreeStatus::default().summary(),
            ChangeSummary::default()
        );
    }

    #[test]
    fn every_in_progress_state_but_bisect_has_a_continue_subcommand() {
        for state in [
            RepoState::Merge,
            RepoState::Revert,
            RepoState::RevertSequence,
            RepoState::CherryPick,
            RepoState::CherryPickSequence,
            RepoState::Rebase,
            RepoState::RebaseInteractive,
            RepoState::RebaseMerge,
            RepoState::ApplyMailbox,
            RepoState::ApplyMailboxOrRebase,
        ] {
            assert!(
                state.continue_subcommand().is_some(),
                "{:?} is shown in the conflict banner and must be continuable",
                state
            );
        }

        // A clean repo has nothing to continue, and a bisect advances by judging
        // the checked-out commit rather than by continuing.
        assert_eq!(RepoState::Clean.continue_subcommand(), None);
        assert_eq!(RepoState::Bisect.continue_subcommand(), None);
    }

    #[test]
    fn continue_subcommand_names_the_operation_that_stopped() {
        assert_eq!(RepoState::Merge.continue_subcommand(), Some("merge"));
        assert_eq!(
            RepoState::CherryPickSequence.continue_subcommand(),
            Some("cherry-pick")
        );
        assert_eq!(
            RepoState::RevertSequence.continue_subcommand(),
            Some("revert")
        );
        assert_eq!(RepoState::RebaseMerge.continue_subcommand(), Some("rebase"));
        assert_eq!(
            RepoState::ApplyMailboxOrRebase.continue_subcommand(),
            Some("am")
        );
    }

    #[test]
    fn only_a_run_of_commits_can_skip_one() {
        assert_eq!(
            RepoState::RebaseInteractive.skip_subcommand(),
            Some("rebase")
        );
        assert_eq!(
            RepoState::CherryPickSequence.skip_subcommand(),
            Some("cherry-pick")
        );
        for state in [
            RepoState::Clean,
            RepoState::Merge,
            RepoState::CherryPick,
            RepoState::Bisect,
        ] {
            assert_eq!(state.skip_subcommand(), None);
        }
    }

    #[test]
    fn operation_kind_follows_the_state_that_stopped() {
        assert_eq!(RepoState::Merge.operation_kind(), GitOperationKind::Merge);
        assert_eq!(
            RepoState::CherryPickSequence.operation_kind(),
            GitOperationKind::CherryPick
        );
        assert_eq!(RepoState::Revert.operation_kind(), GitOperationKind::Revert);
        assert_eq!(
            RepoState::RebaseInteractive.operation_kind(),
            GitOperationKind::Rebase
        );
        assert_eq!(RepoState::Bisect.operation_kind(), GitOperationKind::Bisect);
    }

    use super::*;

    #[test]
    fn ref_label_display_name() {
        assert_eq!(RefLabel::Head.display_name(), "HEAD");
        assert_eq!(RefLabel::LocalBranch("main".into()).display_name(), "main");
        assert_eq!(
            RefLabel::RemoteBranch("origin/main".into()).display_name(),
            "origin/main"
        );
        assert_eq!(RefLabel::Tag("v1.0.0".into()).display_name(), "v1.0.0");
    }

    #[test]
    fn compact_refs_merge_matching_local_and_remote_branches() {
        let refs = vec![
            RefLabel::Head,
            RefLabel::LocalBranch("codex/topic".into()),
            RefLabel::RemoteBranch("origin/codex/topic".into()),
            RefLabel::RemoteBranch("upstream/other".into()),
        ];

        assert_eq!(
            compact_ref_labels(&refs),
            vec![
                CompactRefLabel {
                    label: RefLabel::Head,
                    remotes: vec![],
                },
                CompactRefLabel {
                    label: RefLabel::LocalBranch("codex/topic".into()),
                    remotes: vec!["origin".into()],
                },
                CompactRefLabel {
                    label: RefLabel::RemoteBranch("upstream/other".into()),
                    remotes: vec![],
                },
            ]
        );
    }

    #[test]
    fn a_commit_with_no_local_branch_detaches() {
        assert_eq!(commit_checkout(&[], Some("main")), CommitCheckout::Detached);
        let refs = [
            RefLabel::Tag("v1.0.0".into()),
            RefLabel::RemoteBranch("origin/main".into()),
        ];
        assert_eq!(commit_checkout(&refs, None), CommitCheckout::Detached);
    }

    #[test]
    fn a_commit_a_local_branch_names_checks_that_branch_out() {
        let refs = [
            RefLabel::LocalBranch("main".into()),
            RefLabel::RemoteBranch("origin/main".into()),
        ];
        assert_eq!(
            commit_checkout(&refs, Some("feature")),
            CommitCheckout::Branch("main".into())
        );
        // Detached at this very commit: back onto its branch.
        let refs = [RefLabel::Head, RefLabel::LocalBranch("main".into())];
        assert_eq!(
            commit_checkout(&refs, None),
            CommitCheckout::Branch("main".into())
        );
    }

    #[test]
    fn the_branch_already_checked_out_wins_over_its_neighbours() {
        let refs = [
            RefLabel::Head,
            RefLabel::LocalBranch("feature".into()),
            RefLabel::LocalBranch("main".into()),
        ];
        assert_eq!(
            commit_checkout(&refs, Some("main")),
            CommitCheckout::AlreadyCheckedOut("main".into())
        );
        assert_eq!(
            commit_checkout(&refs, Some("other")),
            CommitCheckout::Branch("feature".into())
        );
    }

    #[test]
    fn file_change_kind_short_code() {
        assert_eq!(FileChangeKind::Added.short_code(), "A");
        assert_eq!(FileChangeKind::Modified.short_code(), "M");
        assert_eq!(FileChangeKind::Deleted.short_code(), "D");
        assert_eq!(FileChangeKind::Renamed.short_code(), "R");
        assert_eq!(FileChangeKind::Copied.short_code(), "C");
        assert_eq!(FileChangeKind::TypeChange.short_code(), "T");
        assert_eq!(FileChangeKind::Untracked.short_code(), "?");
        assert_eq!(FileChangeKind::Conflicted.short_code(), "!");
    }

    #[test]
    fn repo_state_from_git2() {
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::Clean),
            RepoState::Clean
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::Merge),
            RepoState::Merge
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::Revert),
            RepoState::Revert
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::RevertSequence),
            RepoState::RevertSequence
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::CherryPick),
            RepoState::CherryPick
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::CherryPickSequence),
            RepoState::CherryPickSequence
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::Bisect),
            RepoState::Bisect
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::Rebase),
            RepoState::Rebase
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::RebaseInteractive),
            RepoState::RebaseInteractive
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::RebaseMerge),
            RepoState::RebaseMerge
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::ApplyMailbox),
            RepoState::ApplyMailbox
        );
        assert_eq!(
            RepoState::from_git2(git2::RepositoryState::ApplyMailboxOrRebase),
            RepoState::ApplyMailboxOrRebase
        );
    }

    #[test]
    fn repo_state_is_clean() {
        assert!(RepoState::Clean.is_clean());
        assert!(!RepoState::Merge.is_clean());
        assert!(!RepoState::Rebase.is_clean());
        assert!(!RepoState::RebaseInteractive.is_clean());
        assert!(!RepoState::CherryPick.is_clean());
        assert!(!RepoState::Bisect.is_clean());
        assert!(!RepoState::ApplyMailbox.is_clean());
    }

    #[test]
    fn repo_state_label() {
        assert_eq!(RepoState::Clean.label().english(), "Clean");
        assert_eq!(RepoState::Merge.label().english(), "Merging");
        assert_eq!(RepoState::Revert.label().english(), "Reverting");
        assert_eq!(RepoState::RevertSequence.label().english(), "Reverting");
        assert_eq!(RepoState::CherryPick.label().english(), "Cherry-picking");
        assert_eq!(
            RepoState::CherryPickSequence.label().english(),
            "Cherry-picking"
        );
        assert_eq!(RepoState::Bisect.label().english(), "Bisecting");
        assert_eq!(RepoState::Rebase.label().english(), "Rebasing");
        assert_eq!(RepoState::RebaseInteractive.label().english(), "Rebasing");
        assert_eq!(RepoState::RebaseMerge.label().english(), "Rebasing");
        assert_eq!(
            RepoState::ApplyMailbox.label().english(),
            "Applying patches"
        );
        assert_eq!(
            RepoState::ApplyMailboxOrRebase.label().english(),
            "Applying patches"
        );
    }

    #[test]
    fn git_operation_kind_name() {
        assert_eq!(GitOperationKind::Fetch.name().english(), "Fetch");
        assert_eq!(GitOperationKind::Pull.name().english(), "Pull");
        assert_eq!(GitOperationKind::Push.name().english(), "Push");
        assert_eq!(GitOperationKind::ForcePush.name().english(), "Force push");
        assert_eq!(GitOperationKind::Checkout.name().english(), "Checkout");
        assert_eq!(GitOperationKind::Merge.name().english(), "Merge");
        assert_eq!(GitOperationKind::CherryPick.name().english(), "Cherry-pick");
        assert_eq!(GitOperationKind::Revert.name().english(), "Revert");
        assert_eq!(GitOperationKind::Reset.name().english(), "Reset");
        assert_eq!(
            GitOperationKind::RemoveRemote.name().english(),
            "Remove remote"
        );
        assert_eq!(GitOperationKind::Commit.name().english(), "Commit");
        assert_eq!(GitOperationKind::Stage.name().english(), "Stage");
        assert_eq!(GitOperationKind::Unstage.name().english(), "Unstage");
        assert_eq!(GitOperationKind::Stash.name().english(), "Stash");
        assert_eq!(GitOperationKind::Branch.name().english(), "Branch");
        assert_eq!(GitOperationKind::Tag.name().english(), "Tag");
        assert_eq!(GitOperationKind::Discard.name().english(), "Discard");
        assert_eq!(GitOperationKind::Rebase.name().english(), "Rebase");
        assert_eq!(GitOperationKind::Bisect.name().english(), "Bisect");
    }

    #[test]
    fn push_kind_records_force() {
        assert_eq!(GitOperationKind::push(false), GitOperationKind::Push);
        assert_eq!(GitOperationKind::push(true), GitOperationKind::ForcePush);
        assert!(GitOperationKind::Push.is_push());
        assert!(GitOperationKind::ForcePush.is_push());
        assert!(!GitOperationKind::Pull.is_push());
    }

    #[test]
    fn either_push_settles_a_failed_push() {
        assert!(GitOperationKind::Push.settles(GitOperationKind::ForcePush));
        assert!(GitOperationKind::ForcePush.settles(GitOperationKind::Push));
        assert!(GitOperationKind::Fetch.settles(GitOperationKind::Fetch));
        assert!(!GitOperationKind::Pull.settles(GitOperationKind::Push));
        assert!(!GitOperationKind::Push.settles(GitOperationKind::Pull));
    }
}
