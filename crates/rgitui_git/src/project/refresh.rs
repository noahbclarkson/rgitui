use anyhow::{Context as _, Result};
use chrono::{TimeZone, Utc};
use git2::{Repository, StatusOptions};
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::types::*;

use super::bisect::{first_bad_commit, BisectLogEntry};
use super::diff::batch_diff_stats;
use super::git_command;
use super::history_cache::{self, HistoryToSave};
use super::watcher::{
    checkout_fingerprint, checkout_git_dir, scan_git_state, GitStateFingerprints,
};
use super::GitProject;
use super::GitProjectEvent;
use super::RefreshData;

pub(super) const MAX_COMMIT_LIMIT: usize = 100_000;

/// The most working-tree status walks one refresh runs at once. Each is a full
/// directory walk, and a repository with a dozen busy worktrees would otherwise
/// start a dozen of them together and saturate the disk.
const MAX_STATUS_THREADS: usize = 4;

/// Bound on the remembered merged and ahead/behind answers. Each entry is a
/// pair of commits, so this is generous; past it the cache starts over rather
/// than growing for the life of the session.
const MAX_GRAPH_ANSWERS: usize = 50_000;

pub(super) fn normalize_commit_limit(limit: usize) -> usize {
    limit.clamp(1, MAX_COMMIT_LIMIT)
}

/// Lock `mutex`, taking the data anyway if a panicking refresh poisoned it.
/// Everything behind these locks is a cache, and a stale entry is corrected by
/// the next refresh; refusing to refresh again would not be.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A checkout's last computed status, and what it was computed with.
pub(super) struct CachedStatus {
    /// [`status_fingerprint`] of the entries the status was built from. Taken
    /// only while line counts are on: a match then saves diffing every changed
    /// file, whereas without them the walk is the whole cost and a fingerprint
    /// would only add the reads it needs.
    pub fingerprint: Option<u64>,
    pub line_stats: bool,
    pub status: Arc<WorkingTreeStatus>,
}

/// Each checkout's last status, by its working directory.
pub(super) type WorktreeStatusCache = HashMap<PathBuf, CachedStatus>;

/// What has changed since a refresh last looked, and so what the next one has
/// to read again.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Dirty {
    /// Checkouts whose working tree or index changed.
    pub roots: HashSet<PathBuf>,
    /// Something outside the working trees changed: a ref, a HEAD, a
    /// checkout's merge or rebase state.
    pub repository: bool,
}

impl Dirty {
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && !self.repository
    }

    pub fn merge(&mut self, other: Dirty) {
        self.roots.extend(other.roots);
        self.repository |= other.repository;
    }
}

/// Commits no remote-tracking branch reaches.
type UnpushedCommits = Arc<HashSet<git2::Oid>>;
/// The cache key and value for [`RefreshCaches::unpushed_commits`].
type UnpushedCacheEntry = (u64, usize, UnpushedCommits);

/// What a project's refreshes carry from one to the next. Shared by the
/// watcher, `GitProject::refresh` and every operation, so whichever of them
/// reads something first saves the others reading it again.
#[derive(Default)]
pub(super) struct RefreshCaches {
    pub worktree_status: Mutex<WorktreeStatusCache>,
    commit_log: Mutex<Option<CommitLogEntry>>,
    refs: Mutex<Option<Arc<RefsSnapshot>>>,
    /// Every checkout's working directory and git directory, as of the last
    /// time the worktree list was read.
    checkouts: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// The git directories as the last refresh or watcher scan found them.
    git_state: Mutex<Option<GitStateFingerprints>>,
    dirty: Mutex<Dirty>,
    /// Checkouts whose last status walk failed, for the watcher to try again.
    unread: Mutex<HashSet<PathBuf>>,
    /// Where the commit list is saved for the next run. `None` saves nothing.
    history_dir: Option<PathBuf>,
    history: Mutex<HistoryRecord>,
    graph: Mutex<GraphAnswers>,
    /// Loaded commits no remote-tracking branch reaches, keyed by the history
    /// and window size they were computed for.
    unpushed: Mutex<Option<UnpushedCacheEntry>>,
}

/// Whether the saved history has been read, and what was last written.
#[derive(Default)]
struct HistoryRecord {
    restored: bool,
    /// `(history_key, commits, has_more)` of the last list saved, so a refresh
    /// that loads the same list does not write the same file again.
    saved: Option<(u64, usize, bool)>,
}

/// Merged and ahead/behind answers by the commits they were measured between.
/// Commits never change, so an answer for a pair holds forever.
#[derive(Default)]
pub(super) struct GraphAnswers {
    /// `(branch tip, target tip)` → whether the branch tip is an ancestor.
    pub merged: HashMap<(git2::Oid, git2::Oid), bool>,
    /// `(local tip, upstream tip)` → `(ahead, behind)`.
    pub ahead_behind: HashMap<(git2::Oid, git2::Oid), (usize, usize)>,
}

impl GraphAnswers {
    pub fn bound(&mut self) {
        if self.merged.len() > MAX_GRAPH_ANSWERS {
            self.merged.clear();
        }
        if self.ahead_behind.len() > MAX_GRAPH_ANSWERS {
            self.ahead_behind.clear();
        }
    }
}

/// Marks taken on by a refresh in progress. See [`RefreshCaches::claim_dirty`].
struct DirtyClaim<'a> {
    caches: &'a RefreshCaches,
    dirty: Dirty,
}

impl DirtyClaim<'_> {
    /// The refresh read everything: the marks are its own now.
    fn keep(mut self) -> Dirty {
        std::mem::take(&mut self.dirty)
    }
}

impl Drop for DirtyClaim<'_> {
    fn drop(&mut self) {
        if !self.dirty.is_empty() {
            self.caches.mark_dirty(std::mem::take(&mut self.dirty));
        }
    }
}

/// The commit list a refresh loaded, and what it was loaded under.
struct CommitLogEntry {
    history_key: u64,
    limit: usize,
    commits: Arc<Vec<CommitInfo>>,
    has_more: bool,
}

/// Whether a list loaded with `entry_limit` under `entry_key` is exactly what
/// `git log` would print for `limit` commits under `history_key`.
///
/// The same limit always is. A list that reached the end of history is also
/// what any larger limit would print, which is what lets a restored window of
/// 400 commits serve a repository with a limit of 1,000 and only 400 commits.
fn commit_log_serves(
    entry_key: u64,
    entry_limit: usize,
    entry_len: usize,
    entry_has_more: bool,
    history_key: u64,
    limit: usize,
) -> bool {
    entry_key == history_key && (entry_limit == limit || (!entry_has_more && entry_len <= limit))
}

impl RefreshCaches {
    /// The commits in `commits` that no remote-tracking branch reaches.
    fn unpushed_commits(
        &self,
        repo_path: &Path,
        history_key: u64,
        commits: &Arc<Vec<CommitInfo>>,
        has_remote: bool,
    ) -> UnpushedCommits {
        let cached = lock(&self.unpushed)
            .as_ref()
            .filter(|(key, len, _)| *key == history_key && *len == commits.len())
            .map(|(_, _, set)| Arc::clone(set));
        if let Some(cached) = cached {
            return cached;
        }
        let computed = match compute_unpushed_commits(repo_path, commits, has_remote) {
            Ok(set) => Arc::new(set),
            Err(error) => {
                log::warn!("Could not tell which commits are unpushed: {error}");
                Arc::new(HashSet::new())
            }
        };
        *lock(&self.unpushed) = Some((history_key, commits.len(), Arc::clone(&computed)));
        computed
    }

    /// Caches that restore the commit list from, and save it to, `dir`.
    pub(super) fn saving_history_in(dir: PathBuf) -> Self {
        Self {
            history_dir: Some(dir),
            ..Self::default()
        }
    }

    /// The commits a refresh loaded, if they are what `git log` would print
    /// for `limit` commits under `history_key`.
    fn reusable_commit_log(
        &self,
        history_key: u64,
        limit: usize,
    ) -> Option<(Arc<Vec<CommitInfo>>, bool)> {
        let entry = lock(&self.commit_log);
        let entry = entry.as_ref().filter(|entry| {
            commit_log_serves(
                entry.history_key,
                entry.limit,
                entry.commits.len(),
                entry.has_more,
                history_key,
                limit,
            )
        })?;
        Some((entry.commits.clone(), entry.has_more))
    }

    fn keep_commit_log(
        &self,
        history_key: u64,
        limit: usize,
        commits: &Arc<Vec<CommitInfo>>,
        has_more: bool,
    ) {
        *lock(&self.commit_log) = Some(CommitLogEntry {
            history_key,
            limit,
            commits: commits.clone(),
            has_more,
        });
    }

    /// The limit the list kept under `history_key` was loaded with, if one is.
    fn kept_window(&self, history_key: u64) -> Option<usize> {
        lock(&self.commit_log)
            .as_ref()
            .filter(|entry| entry.history_key == history_key)
            .map(|entry| entry.limit)
    }

    /// Whether `commits` is the list kept under `history_key`.
    fn holds_commit_log(&self, history_key: u64, commits: &Arc<Vec<CommitInfo>>) -> bool {
        lock(&self.commit_log).as_ref().is_some_and(|entry| {
            entry.history_key == history_key && Arc::ptr_eq(&entry.commits, commits)
        })
    }

    pub(super) fn mark_dirty(&self, dirty: Dirty) {
        lock(&self.dirty).merge(dirty);
    }

    pub(super) fn mark_root_dirty(&self, root: &Path) {
        let mut dirty = lock(&self.dirty);
        if !dirty.roots.contains(root) {
            dirty.roots.insert(root.to_path_buf());
        }
    }

    pub(super) fn has_dirty(&self) -> bool {
        !lock(&self.dirty).is_empty()
    }

    /// Take on everything marked dirty. The marks go back unless the claim is
    /// [kept](DirtyClaim::keep), so a refresh that fails half-way does not
    /// leave a change nobody will read.
    fn claim_dirty(&self) -> DirtyClaim<'_> {
        DirtyClaim {
            caches: self,
            dirty: std::mem::take(&mut *lock(&self.dirty)),
        }
    }

    #[cfg(test)]
    pub(super) fn take_dirty(&self) -> Dirty {
        std::mem::take(&mut *lock(&self.dirty))
    }

    /// Mark every known checkout and the refs dirty: something may have
    /// changed and nothing says what.
    pub(super) fn mark_everything_dirty(&self) {
        let roots = lock(&self.checkouts)
            .iter()
            .map(|(root, _)| root.clone())
            .collect();
        self.mark_dirty(Dirty {
            roots,
            repository: true,
        });
    }

    /// Mark the checkouts whose last status walk failed dirty again.
    pub(super) fn retry_unread(&self) {
        let roots = std::mem::take(&mut *lock(&self.unread));
        self.mark_dirty(Dirty {
            roots,
            repository: false,
        });
    }

    /// Every checkout's working directory and git directory. Before a refresh
    /// has read the worktree list, just the project's own: `workdir` and
    /// `git_dir`.
    pub(super) fn checkouts_or(&self, workdir: &Path, git_dir: &Path) -> Vec<(PathBuf, PathBuf)> {
        let checkouts = lock(&self.checkouts);
        if checkouts.is_empty() {
            vec![(workdir.to_path_buf(), git_dir.to_path_buf())]
        } else {
            checkouts.clone()
        }
    }

    /// Records `current` as the state of the git directories, returning what
    /// moved since the last look. The first look has nothing to compare with
    /// and reports nothing: whoever asked for the first refresh reads
    /// everything anyway.
    pub(super) fn observe_git_state(&self, current: GitStateFingerprints) -> Dirty {
        let mut stored = lock(&self.git_state);
        let moved = stored
            .as_ref()
            .map(|previous| previous.changes_to(&current))
            .unwrap_or_default();
        *stored = Some(current);
        moved
    }

    /// Give every checkout in the worktree list that the recorded git-dir
    /// state has not seen a baseline, so that its next change is noticed. The
    /// refresh that first lists a checkout walks it anyway.
    fn baseline_new_checkouts(&self, common_dir: &Path) {
        let checkouts = lock(&self.checkouts).clone();
        let mut stored = lock(&self.git_state);
        let Some(state) = stored.as_mut() else {
            return;
        };
        for (root, git_dir) in checkouts {
            state
                .checkouts
                .entry(root)
                .or_insert_with(|| checkout_fingerprint(&git_dir, common_dir));
        }
    }

    pub(super) fn graph_answers(&self) -> MutexGuard<'_, GraphAnswers> {
        lock(&self.graph)
    }

    /// The default branch the last refresh found, for saving with a history
    /// that was extended without one.
    fn default_branch(&self) -> Option<String> {
        lock(&self.refs)
            .as_ref()
            .and_then(|refs| refs.default_branch.clone())
    }

    /// Read the history saved by an earlier run and keep it as the commit list
    /// a refresh may reuse. Only the first call does anything; it holds the
    /// lock throughout, so a refresh that starts while the file is being read
    /// waits for it rather than running `git log` beside it.
    ///
    /// Returns the restored list for the caller to show.
    pub(super) fn restore_saved_history(&self, repo_path: &Path) -> Option<RestoredHistory> {
        let dir = self.history_dir.as_deref()?;
        let mut record = lock(&self.history);
        if record.restored {
            return None;
        }
        record.restored = true;
        let repo = Repository::open(repo_path).ok()?;
        let key = history_key(&repo, history_cache::ref_state_fingerprint(&repo), None);
        let saved = history_cache::load(dir, &repo, key)?;
        let commits = Arc::new(saved.commits);
        self.keep_commit_log(key, saved.limit, &commits, saved.has_more_commits);
        record.saved = Some((key, commits.len(), saved.has_more_commits));
        log::debug!(
            "restored {} commits from the saved history of {}",
            commits.len(),
            repo_path.display()
        );
        Some(RestoredHistory {
            commits,
            has_more_commits: saved.has_more_commits,
            default_branch: saved.default_branch,
        })
    }

    /// Save `history` for the next run, unless it is the list saved last.
    fn save_history(&self, repo: &Repository, history: &HistoryToSave<'_>) {
        let Some(dir) = self.history_dir.as_deref() else {
            return;
        };
        if history.commits.is_empty() {
            return;
        }
        let entry = (
            history.history_key,
            history.commits.len(),
            history.has_more_commits,
        );
        let mut record = lock(&self.history);
        if record.saved == Some(entry) {
            return;
        }
        match history_cache::store(dir, repo, history) {
            Ok(()) => record.saved = Some(entry),
            Err(error) => log::debug!("history cache write skipped: {}", error),
        }
    }
}

/// A commit list read back from the saved history.
pub(super) struct RestoredHistory {
    pub commits: Arc<Vec<CommitInfo>>,
    pub has_more_commits: bool,
    pub default_branch: Option<String>,
}

/// Everything the refresh's `git log` output depends on apart from the limit,
/// hashed.
///
/// Commits are immutable, so the list is fixed by where it starts and how it is
/// cut: every branch, remote-tracking branch and tag (`--branches --remotes
/// --tags`), HEAD (labelled on its commit), the commits checkouts are detached
/// at (see [`detached_heads`]) and the author filter. Replace refs and the shallow and graft files change which
/// parents git reports without moving any of those refs, so they are part of
/// the key as well. `ref_fingerprint` is
/// [`history_cache::ref_state_fingerprint`] of `repo`.
fn history_key(repo: &Repository, ref_fingerprint: u64, author_filter: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    ref_fingerprint.hash(&mut hasher);
    detached_heads(repo).hash(&mut hasher);
    if let Ok(replacements) = repo.references_glob("refs/replace/*") {
        let mut replacements: Vec<_> = replacements
            .flatten()
            .map(|reference| (reference.name_bytes().to_vec(), reference.target()))
            .collect();
        replacements.sort();
        replacements.hash(&mut hasher);
    }
    for file in ["shallow", "info/grafts"] {
        std::fs::read(repo.commondir().join(file))
            .ok()
            .hash(&mut hasher);
    }
    author_filter.hash(&mut hasher);
    hasher.finish()
}

/// The commits that checkouts of this repository have checked out with no
/// branch. No ref may lead to them, so `git log` has to be given each one.
///
/// Read from the `HEAD` files rather than by opening every checkout: this is
/// part of the key each refresh compares. A linked worktree whose directory is
/// gone has nothing checked out.
fn detached_heads(repo: &Repository) -> Vec<git2::Oid> {
    let common = repo.commondir();
    let linked = std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| linked_checkout_exists(dir));
    let mut heads: Vec<git2::Oid> = std::iter::once(common.to_path_buf())
        .chain(linked)
        .filter_map(|dir| std::fs::read_to_string(dir.join("HEAD")).ok())
        .filter_map(|head| git2::Oid::from_str(head.trim()).ok())
        .filter(|oid| repo.find_commit(*oid).is_ok())
        .collect();
    heads.sort();
    heads.dedup();
    heads
}

/// Whether the checkout registered in `dir`, a directory under
/// `<common>/worktrees`, is still on disk.
pub(super) fn linked_checkout_exists(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("gitdir")).is_ok_and(|gitdir| {
        let gitdir = Path::new(gitdir.trim());
        // `worktree.useRelativePaths` writes it relative to `dir`.
        dir.join(gitdir).exists()
    })
}

/// Files whose presence in a git directory is a checkout's merge, rebase,
/// cherry-pick, revert or bisect state.
const STATE_FILES: [&str; 8] = [
    "MERGE_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
];

fn hash_file_meta(hasher: &mut DefaultHasher, path: &Path) {
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
        .hash(hasher);
}

/// A checkout's HEAD and in-progress state, from its git directory.
fn hash_checkout_state(hasher: &mut DefaultHasher, git_dir: &Path) {
    std::fs::read(git_dir.join("HEAD")).ok().hash(hasher);
    for name in STATE_FILES {
        git_dir.join(name).exists().hash(hasher);
    }
    // What a bisect has found is read from its log.
    hash_file_meta(hasher, &git_dir.join("BISECT_LOG"));
}

/// Everything the branch, tag, remote, stash and worktree lists are read
/// from, hashed. A refresh that finds it unchanged — a file saved, a hunk
/// staged — reuses those lists instead of reading them again.
///
/// `ref_fingerprint` covers every ref and this checkout's HEAD by content. The
/// rest is cheaper to stand in for: the stash reflog (`git stash drop` rewrites
/// it without moving `refs/stash`), the config (remotes, upstreams, the user's
/// email), this checkout's HEAD reflog (the previous branch), the main
/// checkout's HEAD and state, and each linked worktree's HEAD, state, location
/// and lock.
fn refs_state_key(repo: &Repository, ref_fingerprint: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    ref_fingerprint.hash(&mut hasher);
    let git_dir = repo.path();
    let common = repo.commondir();
    hash_checkout_state(&mut hasher, git_dir);
    hash_checkout_state(&mut hasher, common);
    hash_file_meta(&mut hasher, &common.join("logs/refs/stash"));
    hash_file_meta(&mut hasher, &common.join("config"));
    hash_file_meta(&mut hasher, &git_dir.join("logs/HEAD"));

    let mut linked: Vec<PathBuf> = std::fs::read_dir(common.join("worktrees"))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    linked.sort();
    for dir in &linked {
        dir.file_name().hash(&mut hasher);
        hash_checkout_state(&mut hasher, dir);
        std::fs::read_to_string(dir.join("gitdir"))
            .ok()
            .hash(&mut hasher);
        // Deleting a worktree's directory moves no ref, but it turns the row
        // into a missing one.
        linked_checkout_exists(dir).hash(&mut hasher);
        dir.join("locked").exists().hash(&mut hasher);
    }
    hasher.finish()
}

/// The repository's refs and checkouts as one refresh read them: everything in
/// a snapshot except the working-tree status and the commit list.
struct RefsSnapshot {
    key: u64,
    head_branch: Option<String>,
    head_detached: bool,
    previous_branch: Option<String>,
    repo_state: RepoState,
    branches: Vec<BranchInfo>,
    tags: Vec<TagInfo>,
    /// Tag object → the commit it peels to, so the next read peels only tags
    /// it has not seen.
    peeled_tags: HashMap<git2::Oid, git2::Oid>,
    remotes: Vec<RemoteInfo>,
    push_targets: HashMap<String, PushTarget>,
    stashes: Vec<StashEntry>,
    /// Without status; each refresh attaches the statuses it has.
    worktrees: Vec<WorktreeInfo>,
    first_bad_commits: HashMap<PathBuf, BisectLogEntry>,
    default_branch: Option<String>,
    current_user_email: Option<String>,
}

impl RefreshCaches {
    /// The refs as they are now: the last snapshot when nothing it was read
    /// from has changed, otherwise a fresh read. `reread` reads them fresh
    /// regardless, for a refresh the user asked for — the global config, for
    /// one, is outside what the key covers.
    fn refs_snapshot(
        &self,
        repo: &Repository,
        repo_path: &Path,
        ref_fingerprint: u64,
        reread: bool,
    ) -> Result<Arc<RefsSnapshot>> {
        let key = refs_state_key(repo, ref_fingerprint);
        let previous = lock(&self.refs).clone();
        if let Some(previous) = previous.as_ref().filter(|refs| !reread && refs.key == key) {
            return Ok(previous.clone());
        }
        let snapshot = Arc::new(read_refs(repo, repo_path, key, previous.as_deref())?);
        *lock(&self.checkouts) = snapshot
            .worktrees
            .iter()
            .map(|worktree| {
                let git_dir = if worktree.is_current {
                    repo.path().to_path_buf()
                } else {
                    checkout_git_dir(&worktree.path)
                };
                (worktree.path.clone(), git_dir)
            })
            .collect();
        *lock(&self.refs) = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// The status of each of `worktrees`, in order. A checkout is walked again
    /// when `rescan` says so, when it has no cached status, or when its cached
    /// one was computed with line counts set differently; every other checkout
    /// reuses its last status. Statuses of checkouts no longer in the list are
    /// dropped.
    ///
    /// Where a walk fails, the last status stands and the checkout is noted
    /// for another try; with none it is `None`, "not known", which is not the
    /// same as clean.
    fn statuses_for(
        &self,
        worktrees: &[WorktreeInfo],
        rescan: impl Fn(&Path) -> bool,
        line_stats: bool,
    ) -> Vec<Option<Arc<WorkingTreeStatus>>> {
        let mut statuses: Vec<Option<Arc<WorkingTreeStatus>>> = vec![None; worktrees.len()];
        let mut to_walk = Vec::new();
        {
            let cache = lock(&self.worktree_status);
            for (index, worktree) in worktrees.iter().enumerate() {
                // A missing checkout has nothing to walk; its status is unknown.
                if worktree.is_missing {
                    continue;
                }
                let cached = cache
                    .get(&worktree.path)
                    .filter(|cached| cached.line_stats == line_stats);
                match cached {
                    Some(cached) if !rescan(&worktree.path) => {
                        statuses[index] = Some(cached.status.clone());
                    }
                    _ => to_walk.push(index),
                }
            }
        }

        let roots: Vec<&Path> = to_walk
            .iter()
            .map(|&index| worktrees[index].path.as_path())
            .collect();
        let walked = run_bounded(&roots, MAX_STATUS_THREADS, |root| {
            compute_working_tree_status(root, Some(&self.worktree_status), line_stats)
        });
        for (index, result) in to_walk.into_iter().zip(walked) {
            statuses[index] = match result {
                Ok(status) => Some(status),
                Err(e) => {
                    let path = &worktrees[index].path;
                    log::warn!(
                        "Failed to compute status for worktree {}: {}",
                        path.display(),
                        e
                    );
                    lock(&self.unread).insert(path.clone());
                    lock(&self.worktree_status)
                        .get(path)
                        .map(|cached| cached.status.clone())
                }
            };
        }

        lock(&self.worktree_status)
            .retain(|path, _| worktrees.iter().any(|worktree| &worktree.path == path));
        statuses
    }
}

/// Run `work` over `items` on at most `max_threads` threads, returning the
/// results in the order of `items`. A single item runs on the calling thread.
fn run_bounded<T: Sync, R: Send>(
    items: &[T],
    max_threads: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if items.len() <= 1 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..max_threads.clamp(1, items.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(index) else {
                    break;
                };
                let result = work(item);
                lock(&results)[index] = Some(result);
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .map(|result| result.expect("every item was worked on"))
        .collect()
}

/// Remove valid Co-Authored-By trailer lines from a commit message.
/// Only strips lines that have a parseable `Name <email>` format.
pub(super) fn clean_co_author_lines(message: &str) -> String {
    let prefix = "co-authored-by:";
    let cleaned_lines: Vec<&str> = message
        .lines()
        .filter(|line| {
            let lower = line.trim().to_ascii_lowercase();
            if !lower.starts_with(prefix) {
                return true;
            }
            let rest = &line.trim()[prefix.len()..].trim();
            let has_email = rest.contains('<') && rest.contains('>');
            if !has_email {
                return true;
            }
            if let Some(start) = rest.find('<') {
                if let Some(end) = rest.find('>') {
                    let name = rest[..start].trim();
                    let email = rest[start + 1..end].trim();
                    return name.is_empty() || email.is_empty();
                }
            }
            true
        })
        .collect();
    let cleaned = cleaned_lines.join("\n");
    cleaned.trim_end().to_string()
}

/// Extract Co-Authored-By signatures from a commit message, each once.
///
/// Runs for every commit the log loads, so a message without trailers costs a
/// scan of its lines and nothing is allocated until a trailer is found.
pub fn extract_co_authors(message: &str) -> Vec<Signature> {
    const PREFIX: &str = "co-authored-by:";
    let mut co_authors: Vec<Signature> = Vec::new();
    for line in message.lines() {
        let trimmed = line.trim();
        let is_trailer = trimmed
            .get(..PREFIX.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(PREFIX));
        if !is_trailer {
            continue;
        }
        let rest = trimmed[PREFIX.len()..].trim();
        let (Some(email_start), Some(email_end)) = (rest.find('<'), rest.find('>')) else {
            continue;
        };
        if email_end < email_start {
            continue;
        }
        let name = rest[..email_start].trim();
        let email = rest[email_start + 1..email_end].trim();
        let duplicate = co_authors.iter().any(|known| {
            known.name.to_lowercase() == name.to_lowercase()
                && known.email.eq_ignore_ascii_case(email)
        });
        if !name.is_empty() && !email.is_empty() && !duplicate {
            co_authors.push(Signature {
                name: name.to_string(),
                email: email.to_string(),
            });
        }
    }
    co_authors
}

/// Combined: clean message and extract co-authors in one pass.
#[cfg(test)]
fn parse_co_authors(message: &str) -> (String, Vec<Signature>) {
    let co_authors = extract_co_authors(message);
    let cleaned = clean_co_author_lines(message);
    (cleaned, co_authors)
}

/// Record separator that won't appear in commit messages.
pub(super) const LOG_RECORD_SEP: &str = "\x1e";
/// Field separator within a single commit-log record.
pub(super) const LOG_FIELD_SEP: &str = "\x1d";

/// The `--format` argument value for the commit-log subprocess, shared by the
/// full-refresh loader and the incremental load-more loader so the field layout
/// stays in lockstep. Fields, in order: oid, short_id, author_name,
/// author_email, committer_name, committer_email, timestamp, parent_oids,
/// summary, body.
pub(super) fn commit_log_format() -> String {
    format!(
        "{rs}%H{gs}%h{gs}%an{gs}%ae{gs}%cn{gs}%ce{gs}%ct{gs}%P{gs}%s{gs}%b{gs}",
        rs = LOG_RECORD_SEP,
        gs = LOG_FIELD_SEP,
    )
}

/// Parse the stdout of a `git log --format=commit_log_format()` invocation into
/// `CommitInfo`s, attaching ref labels from `ref_map`.
///
/// Every record in `stdout` is parsed; pagination (the `-(limit + 1)` extra
/// record that signals "there are more", and the stable-cursor windowing used
/// by the incremental loader) is owned by the callers, so a single parser
/// serves both the full-refresh and load-more paths.
pub(super) fn parse_git_log_records(
    stdout: &str,
    ref_map: &HashMap<git2::Oid, Vec<RefLabel>>,
) -> Vec<CommitInfo> {
    let mut commits = Vec::new();

    for record in stdout.split(LOG_RECORD_SEP) {
        let record = record.trim();
        if record.is_empty() {
            continue;
        }

        let fields: Vec<&str> = record.splitn(11, LOG_FIELD_SEP).collect();
        if fields.len() < 10 {
            continue;
        }

        let oid = match git2::Oid::from_str(fields[0]) {
            Ok(o) => o,
            Err(_) => continue,
        };
        let short_id = fields[1].to_string();
        let author_name = fields[2].to_string();
        let author_email = fields[3].to_string();
        let committer_name = fields[4].to_string();
        let committer_email = fields[5].to_string();
        let timestamp: i64 = fields[6].parse().unwrap_or(0);
        let parent_oids: Vec<git2::Oid> = fields[7]
            .split_whitespace()
            .filter_map(|s| git2::Oid::from_str(s).ok())
            .collect();
        let summary = fields[8].to_string();
        let body = fields[9].trim();
        let (message, co_authors) = if body.is_empty() {
            (summary.clone(), Vec::new())
        } else {
            (
                format!("{}\n\n{}", summary, clean_co_author_lines(body)),
                extract_co_authors(body),
            )
        };

        let time = Utc.timestamp_opt(timestamp, 0).single();
        let refs = ref_map.get(&oid).cloned().unwrap_or_default();

        commits.push(CommitInfo {
            oid,
            short_id,
            summary,
            message,
            author: Signature {
                name: author_name,
                email: author_email,
            },
            committer: Signature {
                name: committer_name,
                email: committer_email,
            },
            co_authors,
            time: time.unwrap_or_else(Utc::now),
            parent_oids,
            refs,
            is_signed: false,
        });
    }

    commits
}

/// Canonical form used to compare two working-tree paths for identity. Git
/// reports the same checkout through several spellings (trailing separator,
/// `/` vs `\` on Windows, differing case), so raw `PathBuf` equality would let
/// the same worktree appear twice. Falls back to the path as given when it
/// cannot be resolved — e.g. a registry entry whose directory was deleted.
fn worktree_identity(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The branch HEAD names, whether or not it has a commit yet, or `None` while
/// HEAD is detached. On the unborn branch of a new repository `repo.head()`
/// fails, but HEAD still says which branch the first commit goes to.
pub(crate) fn checked_out_branch(repo: &Repository) -> Option<String> {
    repo.find_reference("HEAD")
        .ok()?
        .symbolic_target()
        .ok()
        .flatten()?
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
}

/// Read the checked-out branch and HEAD commit of `repo`. A branch with no
/// HEAD commit is one that has no commits yet.
///
/// git2's `shorthand()` returns a short OID rather than `None` on a detached
/// HEAD, so the detached case is reported separately and `branch` left empty —
/// otherwise every caller renders `a1b2c3d` as if it were a branch name.
fn head_summary(repo: &Repository) -> (Option<String>, bool, Option<git2::Oid>) {
    let detached = repo.head_detached().unwrap_or(false);
    let head = repo.head().ok();
    let branch = if detached {
        None
    } else {
        head.as_ref()
            .and_then(|h| h.shorthand().ok().map(String::from))
            .or_else(|| checked_out_branch(repo))
    };
    let head_oid = head.and_then(|h| h.target());
    (branch, detached, head_oid)
}

/// The branch a HEAD reflog message says HEAD was switched away from.
///
/// Every checkout records `checkout: moving from <from> to <to>` — git's own
/// `checkout` and `switch`, and libgit2's `set_head` and `set_head_detached`
/// alike. `<from>` is a branch name, or a commit id when HEAD was already
/// detached. Ref names cannot contain spaces, so the first ` to ` ends it.
fn checkout_source(message: &str) -> Option<&str> {
    let (from, _to) = message
        .strip_prefix("checkout: moving from ")?
        .split_once(" to ")?;
    (!from.is_empty()).then_some(from)
}

/// The local branch HEAD was most recently switched away from, other than
/// `current`, provided it still exists.
///
/// Commits HEAD was detached at are passed over rather than ending the search,
/// so after stepping from commit to commit the branch the user started on is
/// still what comes back.
pub(crate) fn previous_branch(repo: &Repository, current: Option<&str>) -> Option<String> {
    let reflog = repo.reflog("HEAD").ok()?;
    reflog
        .iter()
        .filter_map(|entry| {
            entry
                .message()
                .ok()
                .flatten()
                .and_then(checkout_source)
                .map(str::to_owned)
        })
        .find(|from| {
            Some(from.as_str()) != current
                && repo.find_branch(from, git2::BranchType::Local).is_ok()
        })
}

/// The local branch the checkout at `worktree_path` was most recently
/// switched away from, which `git switch -` would return to.
pub fn previous_branch_in(worktree_path: &Path) -> Option<String> {
    let repo = Repository::open(worktree_path).ok()?;
    let (current, _, _) = head_summary(&repo);
    previous_branch(&repo, current.as_deref())
}

/// Build a [`WorktreeInfo`] for the checkout at `path` by opening it directly.
fn worktree_info_at(
    name: String,
    path: PathBuf,
    is_locked: bool,
    is_current: bool,
) -> WorktreeInfo {
    let is_missing = !path.is_dir();
    let opened = Repository::open(&path);
    let (branch, head_detached, head_oid) = opened
        .as_ref()
        .map(head_summary)
        .unwrap_or((None, false, None));
    let state = opened
        .as_ref()
        .map(|repo| RepoState::from_git2(repo.state()))
        .unwrap_or(RepoState::Clean);
    WorktreeInfo {
        name,
        path,
        is_locked,
        is_current,
        branch,
        head_detached,
        head_oid,
        status: None,
        state,
        last_modified: None,
        is_missing,
    }
}

/// Gather information about all worktrees attached to this repository.
///
/// Three sources are merged, deduplicated by canonical path:
/// 1. `repo.workdir()` — the checkout rgitui was opened on (`is_current`).
/// 2. The main checkout, derived from the common git dir. It is absent from
///    `repo.worktrees()` (which lists only *linked* worktrees), so without this
///    step it has no row at all when rgitui was opened on a linked worktree.
/// 3. `repo.worktrees()` — the linked-worktree registry, which still contains
///    the current checkout when that checkout is itself a linked worktree.
fn gather_worktrees(repo: &Repository) -> Vec<WorktreeInfo> {
    let mut worktrees = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    // The checkout this Repository handle points at.
    let workdir = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
    let current_name = workdir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("main")
        .to_string();
    let (branch, head_detached, head_oid) = head_summary(repo);
    seen.insert(worktree_identity(&workdir));
    worktrees.push(WorktreeInfo {
        name: current_name,
        path: workdir,
        is_locked: false,
        is_current: true,
        branch,
        head_detached,
        head_oid,
        status: None,
        state: RepoState::from_git2(repo.state()),
        last_modified: None,
        is_missing: false,
    });

    // The main checkout, when this handle was opened on a linked worktree. A
    // linked worktree's git dir is `<common>/worktrees/<name>`, so the common
    // dir's parent is where the main working directory should be. That is only
    // a guess — a bare repository has no checkout there, and an unrelated
    // repository could sit at that path — so it counts only if opening it
    // yields a working directory sharing our common git dir.
    let common_dir = repo.commondir().to_path_buf();
    if common_dir != repo.path() {
        if let Some(main_workdir) = common_dir
            .parent()
            .and_then(|candidate| Repository::open(candidate).ok())
            .filter(|main| main.commondir() == common_dir)
            .and_then(|main| main.workdir().map(Path::to_path_buf))
        {
            if seen.insert(worktree_identity(&main_workdir)) {
                if let Some(name) = main_workdir.file_name().and_then(|n| n.to_str()) {
                    let name = name.to_string();
                    worktrees.push(worktree_info_at(name, main_workdir, false, false));
                }
            }
        }
    }

    // The linked-worktree registry, shared by every checkout of this repository.
    if let Ok(names) = repo.worktrees() {
        for name in names.iter().filter_map(|name| name.ok().flatten()) {
            if name.is_empty() {
                continue;
            }
            if let Ok(wt) = repo.find_worktree(name) {
                let path = wt.path().to_path_buf();
                if !seen.insert(worktree_identity(&path)) {
                    // Already listed — this is the checkout rgitui was opened on.
                    continue;
                }
                let is_locked = match wt.is_locked() {
                    Ok(git2::WorktreeLockStatus::Locked(_)) => true,
                    Ok(git2::WorktreeLockStatus::Unlocked) | Err(_) => false,
                };
                worktrees.push(worktree_info_at(name.to_string(), path, is_locked, false));
            }
        }
    }

    // Sort: current worktree first, then alphabetically by name
    worktrees.sort_by(|a, b| {
        if a.is_current != b.is_current {
            return b.is_current.cmp(&a.is_current);
        }
        a.name.cmp(&b.name)
    });

    worktrees
}

/// Files at or below this size are content-hashed in full when fingerprinting
/// the working tree; larger ones are sampled (see [`mix_file_contents`]).
const FINGERPRINT_FULL_READ_LIMIT: u64 = 64 * 1024;

/// Bytes taken from each end of a file that exceeds the full-read limit.
const FINGERPRINT_SAMPLE_LEN: u64 = 32 * 1024;

/// Mix a workdir file's contents into `hasher`, reading a bounded number of
/// bytes.
///
/// Size and mtime alone are not enough: a coarse-timestamp filesystem (FAT32,
/// some network/WSL/SMB mounts) can hold both steady across an edit. But
/// reading whole files here is unaffordable — this runs for every modified file
/// on every refresh, including the watcher's cached path, so a single large
/// file in the working tree would be re-read every few hundred milliseconds.
///
/// Small files are hashed whole. Larger ones are sampled at both ends, which
/// still catches ordinary edits while keeping the work per file constant.
fn mix_file_contents(hasher: &mut DefaultHasher, path: &Path, len: u64) {
    use std::io::{Read as _, Seek as _, SeekFrom};

    if len <= FINGERPRINT_FULL_READ_LIMIT {
        if let Ok(contents) = std::fs::read(path) {
            contents.hash(hasher);
        }
        return;
    }

    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let sample = FINGERPRINT_SAMPLE_LEN as usize;
    let mut buf = vec![0u8; sample];

    if file.read_exact(&mut buf).is_ok() {
        buf.hash(hasher);
    }
    if file.seek(SeekFrom::End(-(sample as i64))).is_ok() && file.read_exact(&mut buf).is_ok() {
        buf.hash(hasher);
    }
}

/// Build a fingerprint of the line counts a set of `repo.statuses()` entries
/// would produce, so that a match can skip diffing every changed file.
///
/// Captures: file paths, status flags, the blob OIDs each change is measured
/// between (HEAD and index for a staged one, index for an unstaged one), and
/// mtime+size plus bounded content sampling for files changed on disk
/// (content changes that don't move through the index). Untracked files are
/// sampled too: one stays untracked however it is edited, so its contents are
/// all that separate one line count from the next.
fn status_fingerprint(repo_path: &Path, statuses: &git2::Statuses<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    let read_from_disk = git2::Status::WT_MODIFIED
        | git2::Status::WT_RENAMED
        | git2::Status::WT_TYPECHANGE
        | git2::Status::WT_NEW;
    for entry in statuses.iter() {
        let path = entry.path().unwrap_or("");
        path.hash(&mut hasher);
        entry.status().bits().hash(&mut hasher);
        // Both ends of each diff, not just the index: a reset can move HEAD or
        // the index beneath a change whose flags and on-disk file stay put.
        if let Some(delta) = entry.head_to_index() {
            delta.old_file().id().as_bytes().hash(&mut hasher);
            delta.new_file().id().as_bytes().hash(&mut hasher);
        }
        if let Some(delta) = entry.index_to_workdir() {
            delta.old_file().id().as_bytes().hash(&mut hasher);
        }
        if entry.status().intersects(read_from_disk) {
            let full_path = repo_path.join(path);
            if let Ok(meta) = std::fs::metadata(&full_path) {
                meta.len().hash(&mut hasher);
                if let Ok(mtime) = meta.modified() {
                    mtime.hash(&mut hasher);
                }
                mix_file_contents(&mut hasher, &full_path, meta.len());
            }
        }
    }
    hasher.finish()
}

/// The newest modification time, in Unix seconds, of the first
/// [`LAST_MODIFIED_SAMPLE`] of `paths` under `root` that exist. Only `stat`s.
fn newest_modification(root: &Path, paths: impl Iterator<Item = PathBuf>) -> Option<i64> {
    paths
        .take(LAST_MODIFIED_SAMPLE)
        .filter_map(|path| std::fs::metadata(root.join(path)).ok()?.modified().ok())
        .max()
        .map(|newest| chrono::DateTime::<Utc>::from(newest).timestamp())
}

/// Walk the checkout at `repo_path` for its status, recording the result in
/// `cache` when one is given.
///
/// `line_stats` controls whether each file's added and removed line counts are
/// computed. That diffs every changed file, so it is skipped unless the counts
/// are shown; without it every `FileStatus` reports zero for both.
fn compute_working_tree_status(
    repo_path: &Path,
    cache: Option<&Mutex<WorktreeStatusCache>>,
    line_stats: bool,
) -> Result<Arc<WorkingTreeStatus>> {
    let repo = Repository::open(repo_path)?;
    let mut wt_status = WorkingTreeStatus::default();

    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_unmodified(false);

    let statuses = repo.statuses(Some(&mut opts))?;
    // libgit2 reports the files a sparse checkout leaves out as deleted.
    let filter = crate::sparse::StatusFilter::new(&repo, &statuses);

    // With line counts on, an unchanged fingerprint means the counts would come
    // out the same, and reusing them skips diffing every changed file. Without
    // them the walk above was the whole cost, so there is nothing to save.
    let fingerprint =
        (line_stats && cache.is_some()).then(|| status_fingerprint(repo_path, &statuses));
    if let (Some(fp), Some(cache)) = (fingerprint, cache) {
        if let Some(cached) = lock(cache).get(repo_path) {
            if cached.line_stats && cached.fingerprint == Some(fp) {
                log::debug!("worktree status cache hit: {}", repo_path.display());
                return Ok(cached.status.clone());
            }
        }
    }

    // Scoped OS threads rather than the executor: this whole function already
    // runs on a background thread and borrows `repo_path`, so a scope keeps the
    // borrow and costs two thread spawns, where routing through the executor
    // would make every gather function async up to its call sites.
    let (staged_stats, unstaged_stats) = if line_stats {
        std::thread::scope(|s| {
            let staged_handle = s.spawn(|| {
                let repo = Repository::open(repo_path).ok();
                repo.as_ref()
                    .map(|r| batch_diff_stats(r, true))
                    .unwrap_or_default()
            });
            let unstaged_handle = s.spawn(|| {
                let repo = Repository::open(repo_path).ok();
                repo.as_ref()
                    .map(|r| batch_diff_stats(r, false))
                    .unwrap_or_default()
            });
            (
                staged_handle.join().unwrap_or_default(),
                unstaged_handle.join().unwrap_or_default(),
            )
        })
    } else {
        Default::default()
    };

    wt_status.last_modified = newest_modification(
        repo_path,
        statuses
            .iter()
            .filter(|entry| !entry.status().intersects(git2::Status::WT_DELETED))
            .filter_map(|entry| entry.path().ok().map(PathBuf::from)),
    );

    for entry in statuses.iter() {
        let st = filter.status(&entry);
        if st.is_empty() {
            continue;
        }
        let path = PathBuf::from(entry.path().unwrap_or(""));

        if st.intersects(
            git2::Status::INDEX_NEW
                | git2::Status::INDEX_MODIFIED
                | git2::Status::INDEX_DELETED
                | git2::Status::INDEX_RENAMED
                | git2::Status::INDEX_TYPECHANGE,
        ) {
            let kind = if st.contains(git2::Status::INDEX_NEW) {
                FileChangeKind::Added
            } else if st.contains(git2::Status::INDEX_MODIFIED) {
                FileChangeKind::Modified
            } else if st.contains(git2::Status::INDEX_DELETED) {
                FileChangeKind::Deleted
            } else if st.contains(git2::Status::INDEX_RENAMED) {
                FileChangeKind::Renamed
            } else {
                FileChangeKind::TypeChange
            };
            let &(additions, deletions) = staged_stats.get(&path).unwrap_or(&(0, 0));
            wt_status.staged.push(FileStatus {
                path: path.clone(),
                kind,
                old_path: None,
                additions,
                deletions,
            });
        }

        if st.intersects(
            git2::Status::WT_NEW
                | git2::Status::WT_MODIFIED
                | git2::Status::WT_DELETED
                | git2::Status::WT_RENAMED
                | git2::Status::WT_TYPECHANGE,
        ) {
            let kind = if st.contains(git2::Status::WT_NEW) {
                FileChangeKind::Untracked
            } else if st.contains(git2::Status::WT_MODIFIED) {
                FileChangeKind::Modified
            } else if st.contains(git2::Status::WT_DELETED) {
                FileChangeKind::Deleted
            } else if st.contains(git2::Status::WT_RENAMED) {
                FileChangeKind::Renamed
            } else {
                FileChangeKind::TypeChange
            };
            let &(additions, deletions) = unstaged_stats.get(&path).unwrap_or(&(0, 0));
            wt_status.unstaged.push(FileStatus {
                path: path.clone(),
                kind,
                old_path: None,
                additions,
                deletions,
            });
        }

        if st.contains(git2::Status::CONFLICTED) {
            wt_status.unstaged.push(FileStatus {
                path,
                kind: FileChangeKind::Conflicted,
                old_path: None,
                additions: 0,
                deletions: 0,
            });
        }
    }

    let status = Arc::new(wt_status);
    if let Some(cache) = cache {
        lock(cache).insert(
            repo_path.to_path_buf(),
            CachedStatus {
                fingerprint,
                line_stats,
                status: status.clone(),
            },
        );
    }

    Ok(status)
}

/// Read a complete snapshot of the repository at `repo_path` with nothing
/// cached, loading up to `commit_limit` commits. Ahead/behind counts and merged
/// flags are left unknown, as in every snapshot: `refresh_ahead_behind` fills
/// them in.
pub fn gather_refresh_data(repo_path: &Path, commit_limit: usize) -> Result<RefreshData> {
    RefreshRequest::everything(repo_path.to_path_buf(), commit_limit, Arc::default()).gather()
}

/// One refresh: what to read, and the caches it may reuse.
///
/// Built on the UI thread from the project's state, then gathered on a
/// background thread.
pub(super) struct RefreshRequest {
    pub repo_path: PathBuf,
    /// How many commits to load: at least the window the project shows, so a
    /// refresh never drops history the user paged in.
    pub limit: usize,
    /// A shorter window for when `git log` has to run at all, so a cold open
    /// paints before the whole history is read. The caller pages in the rest.
    pub first_batch: Option<usize>,
    /// "My Commits": only this author's commits.
    pub author_filter: Option<String>,
    pub caches: Arc<RefreshCaches>,
    /// Walk every checkout's status, not only those known to have changed.
    pub rescan_all: bool,
    /// Checkouts to walk in addition to whatever is dirty — the one an
    /// operation just changed.
    pub roots: Vec<PathBuf>,
}

impl RefreshRequest {
    /// A refresh that walks every checkout and loads `limit` commits.
    pub fn everything(repo_path: PathBuf, limit: usize, caches: Arc<RefreshCaches>) -> Self {
        Self {
            repo_path,
            limit,
            first_batch: None,
            author_filter: None,
            caches,
            rescan_all: true,
            roots: Vec::new(),
        }
    }

    /// Gather the snapshot.
    ///
    /// Reads only what may have changed. The git directories are fingerprinted
    /// first, and any checkout whose index or HEAD moved is walked along with
    /// those the watcher marked dirty and those the request names. The branch,
    /// tag, remote, stash and worktree lists are read again only when a ref or
    /// the git directory state they come from changed. `git log` runs only
    /// when the refs, HEAD, limit or author filter differ from the list it
    /// last printed.
    pub fn gather(&self) -> Result<RefreshData> {
        let started = std::time::Instant::now();
        let caches = &*self.caches;
        let limit = normalize_commit_limit(self.limit);
        let author_filter = self.author_filter.as_deref();
        let repo = Repository::open(&self.repo_path).with_context(|| {
            format!("Failed to open repository at {}", self.repo_path.display())
        })?;
        let line_stats = rgitui_settings::change_line_stats_enabled();

        // Look at the git directories before reading anything, so whatever
        // moves while this runs is still a change to the next look.
        let checkouts = caches.checkouts_or(&self.repo_path, repo.path());
        let moved = caches.observe_git_state(scan_git_state(repo.commondir(), &checkouts));
        let mut covered = caches.claim_dirty();
        covered.dirty.merge(moved);

        let ref_fingerprint = history_cache::ref_state_fingerprint(&repo);
        let refs =
            caches.refs_snapshot(&repo, &self.repo_path, ref_fingerprint, self.rescan_all)?;
        caches.baseline_new_checkouts(repo.commondir());

        let mut worktrees = refs.worktrees.clone();
        // A checkout is named here by whoever saw it change — the watcher, an
        // operation — and there by git's worktree list, and the two can spell
        // one directory differently (a symlinked temp directory, a short
        // Windows path name). Compared as written, a mark would miss its
        // checkout and that checkout's status would never be read again.
        let marked: HashSet<PathBuf> = covered
            .dirty
            .roots
            .iter()
            .chain(self.roots.iter())
            .map(|root| worktree_identity(root))
            .collect();
        let statuses = caches.statuses_for(
            &worktrees,
            |root| self.rescan_all || marked.contains(&worktree_identity(root)),
            line_stats,
        );
        for (worktree, status) in worktrees.iter_mut().zip(statuses) {
            worktree.last_modified = status.as_ref().and_then(|status| status.last_modified);
            worktree.status = status;
        }
        // The current checkout always has a status to show; a failed walk
        // shows it clean rather than blank.
        let status = worktrees
            .iter()
            .find(|worktree| worktree.is_current)
            .and_then(|worktree| worktree.status.clone())
            .unwrap_or_default();

        let key = history_key(&repo, ref_fingerprint, author_filter);
        // A refresh that starts the list over keeps a longer window it already
        // holds for these refs — typically the one restored from the last
        // run — rather than cutting it back to the configured limit.
        let limit = match self.first_batch {
            Some(_) => normalize_commit_limit(limit.max(caches.kept_window(key).unwrap_or(0))),
            None => limit,
        };
        let (recent_commits, has_more_commits) = match caches.reusable_commit_log(key, limit) {
            Some(reused) => {
                log::debug!(
                    "git log skipped: refs unchanged, reusing {} commits",
                    reused.0.len()
                );
                reused
            }
            None => {
                let run_limit = self
                    .first_batch
                    .map_or(limit, |batch| batch.clamp(1, limit));
                let (commits, has_more) = run_commit_log(
                    &repo,
                    &self.repo_path,
                    &refs.branches,
                    &refs.tags,
                    run_limit,
                    author_filter,
                )?;
                let commits = Arc::new(commits);
                // Keyed on the refs as they were before the log ran. If they
                // moved while it ran, the output may belong to either state,
                // so it is not kept for either.
                let unchanged = history_key(
                    &repo,
                    history_cache::ref_state_fingerprint(&repo),
                    author_filter,
                ) == key;
                if unchanged {
                    caches.keep_commit_log(key, run_limit, &commits, has_more);
                    if author_filter.is_none() && run_limit == limit {
                        caches.save_history(
                            &repo,
                            &HistoryToSave {
                                history_key: key,
                                limit,
                                commits: &commits,
                                has_more_commits: has_more,
                                default_branch: refs.default_branch.as_deref(),
                            },
                        );
                    }
                }
                (commits, has_more)
            }
        };
        let has_remote = refs
            .branches
            .iter()
            .any(|branch| branch.is_remote && branch.tip_oid.is_some());
        let unpushed_commits =
            caches.unpushed_commits(&self.repo_path, key, &recent_commits, has_remote);

        log::info!(
            "refresh gathered in {:?}: {} commits, {} branches, {} checkouts, staged={} unstaged={}",
            started.elapsed(),
            recent_commits.len(),
            refs.branches.len(),
            worktrees.len(),
            status.staged.len(),
            status.unstaged.len()
        );
        Ok(RefreshData {
            head_branch: refs.head_branch.clone(),
            head_detached: refs.head_detached,
            previous_branch: refs.previous_branch.clone(),
            repo_state: refs.repo_state,
            branches: refs.branches.clone(),
            tags: refs.tags.clone(),
            remotes: refs.remotes.clone(),
            push_targets: refs.push_targets.clone(),
            stashes: refs.stashes.clone(),
            worktrees,
            first_bad_commits: refs.first_bad_commits.clone(),
            status,
            recent_commits,
            unpushed_commits,
            has_more_commits,
            default_branch: refs.default_branch.clone(),
            current_user_email: refs.current_user_email.clone(),
            author_filter: self.author_filter.clone(),
            covered: covered.keep(),
        })
    }
}

/// Read the refs, stashes and worktree list of `repo`. Tip commit details and
/// peeled tags are carried over from `previous` for every tip it already had,
/// so a commit costs one commit lookup rather than one per branch.
fn read_refs(
    repo: &Repository,
    repo_path: &Path,
    key: u64,
    previous: Option<&RefsSnapshot>,
) -> Result<RefsSnapshot> {
    let (head_branch, head_detached, _) = head_summary(repo);
    let previous_branch = previous_branch(repo, head_branch.as_deref());
    let repo_state = RepoState::from_git2(repo.state());

    // Current user email (for "My Branches" / "My Commits" filtering)
    let current_user_email = repo
        .config()
        .ok()
        .and_then(|cfg| cfg.get_string("user.email").ok());

    let known_tips: HashMap<git2::Oid, (Option<i64>, Option<String>)> = previous
        .map(|previous| {
            previous
                .branches
                .iter()
                .filter_map(|branch| {
                    branch
                        .tip_oid
                        .map(|tip| (tip, (branch.last_commit_time, branch.author_email.clone())))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut branches: Vec<BranchInfo> = Vec::new();
    for branch_result in repo.branches(None)? {
        // One unusable ref — `main 2`, the copy a file-sync tool leaves beside
        // `main` — is no reason to show none of the others. git skips it too.
        let (branch, branch_type) = match branch_result {
            Ok(found) => found,
            Err(e) => {
                log::warn!("Skipping a branch that could not be read: {}", e);
                continue;
            }
        };
        let name = branch.name().ok().flatten().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }

        let is_head = branch.is_head();
        let is_remote = branch_type == git2::BranchType::Remote;
        let tip_oid = branch.get().target();

        let upstream = branch
            .upstream()
            .ok()
            .and_then(|u| u.name().ok().flatten().map(String::from));

        let (last_commit_time, author_email) = match tip_oid {
            Some(tip) => known_tips.get(&tip).cloned().unwrap_or_else(|| {
                repo.find_commit(tip)
                    .map(|commit| {
                        (
                            Some(commit.time().seconds()),
                            commit.author().email().ok().map(String::from),
                        )
                    })
                    .unwrap_or((None, None))
            }),
            None => (None, None),
        };

        // Ahead/behind and the merged flags are left unknown: each needs a
        // walk over history and decides no more than how a sidebar row looks,
        // so `refresh_ahead_behind` fills them in once the snapshot is on
        // screen. `None` means "not computed", which `apply_refresh_data`
        // reads as "keep what was already known".
        branches.push(BranchInfo {
            name,
            is_head,
            is_remote,
            upstream,
            ahead: None,
            behind: None,
            tip_oid,
            author_email,
            last_commit_time,
            is_merged_into_main: None,
            is_merged_into_head: None,
        });
    }
    branches.sort_by(|a, b| {
        b.is_head
            .cmp(&a.is_head)
            .then(a.is_remote.cmp(&b.is_remote))
            .then_with(|| crate::natural_cmp(&a.name, &b.name))
    });

    let known_tags = previous.map(|previous| &previous.peeled_tags);
    let mut tags = Vec::new();
    let mut peeled_tags = HashMap::new();
    if let Err(e) = repo.tag_foreach(|oid, name_bytes| {
        if let Ok(name) = std::str::from_utf8(name_bytes) {
            let name = name.strip_prefix("refs/tags/").unwrap_or(name).to_string();
            let peeled_oid = known_tags
                .and_then(|known| known.get(&oid).copied())
                .unwrap_or_else(|| {
                    repo.find_object(oid, None)
                        .and_then(|object| object.peel_to_commit())
                        .map(|commit| commit.id())
                        .unwrap_or(oid)
                });
            peeled_tags.insert(oid, peeled_oid);
            tags.push(TagInfo {
                name,
                oid: peeled_oid,
                message: None,
            });
        }
        true
    }) {
        log::warn!("Failed to enumerate repository tags: {}", e);
    }
    tags.sort_by(|a, b| crate::newest_tag_first(&a.name, &b.name));

    let mut remotes = Vec::new();
    for name in repo
        .remotes()?
        .iter()
        .filter_map(|name| name.ok().flatten())
    {
        if let Ok(remote) = repo.find_remote(name) {
            remotes.push(RemoteInfo {
                name: name.to_string(),
                url: remote.url().ok().map(String::from),
                push_url: remote.pushurl().ok().flatten().map(String::from),
            });
        }
    }

    let push_targets = super::tracking::Tracking::of(repo)
        .map(|tracking| {
            tracking.push_targets(
                branches
                    .iter()
                    .filter(|branch| !branch.is_remote)
                    .map(|branch| branch.name.as_str()),
            )
        })
        .unwrap_or_default();

    // `stash_foreach` needs a mutable handle.
    let mut stashes = Vec::new();
    if let Ok(mut stash_repo) = Repository::open(repo_path) {
        let _ = stash_repo.stash_foreach(|stash_index, message, oid| {
            stashes.push(StashEntry {
                index: stash_index,
                message: message.to_string(),
                oid: *oid,
                time: repo
                    .find_commit(*oid)
                    .ok()
                    .map(|commit| commit.time().seconds()),
            });
            true
        });
    }

    let worktrees = gather_worktrees(repo);
    let first_bad_commits = worktrees
        .iter()
        .filter(|worktree| worktree.state == RepoState::Bisect)
        .filter_map(|worktree| {
            let found = first_bad_commit(&Repository::open(&worktree.path).ok()?)?;
            Some((worktree.path.clone(), found))
        })
        .collect();

    let default_branch = repo
        .find_reference("refs/remotes/origin/HEAD")
        .ok()
        .and_then(|reference| {
            reference
                .symbolic_target()
                .ok()
                .flatten()
                .map(str::to_owned)
        })
        .and_then(|target| {
            target
                .strip_prefix("refs/remotes/origin/")
                .map(str::to_owned)
        });

    Ok(RefsSnapshot {
        key,
        head_branch,
        head_detached,
        previous_branch,
        repo_state,
        branches,
        tags,
        peeled_tags,
        remotes,
        push_targets,
        stashes,
        worktrees,
        first_bad_commits,
        default_branch,
        current_user_email,
    })
}

/// The `git log` output for `count` commits after the first `skip`, starting
/// from every branch, remote-tracking branch, tag and detached HEAD.
///
/// `--branches` makes git give up on the whole history when one branch points
/// at a commit that is missing, or has a name git does not accept. Then the
/// history is read again from the tips that can be, so one broken ref does not
/// empty the window.
fn git_log(
    repo: &Repository,
    repo_path: &Path,
    author_filter: Option<&str>,
    skip: usize,
    count: usize,
) -> Result<String> {
    let command = || {
        let mut cmd = git_command();
        // `--topo-order` makes the subprocess emit commits in topological
        // order (descendants before ancestors), the invariant the graph layout
        // relies on. Without it git defaults to commit-date order, which is
        // non-monotonic with topology for rebased/amended/cherry-picked or
        // clock-skewed history and produces dangling lanes and misdrawn merges.
        cmd.current_dir(repo_path).args([
            "log",
            "--topo-order",
            &format!("--format={}", commit_log_format()),
        ]);
        // Preserve an active "My Commits" filter across watcher/operation
        // refreshes; without it the filtered list would be replaced by the full
        // unfiltered log.
        if let Some(author) = author_filter {
            cmd.arg("--fixed-strings");
            cmd.arg(format!("--author={}", author));
        }
        if skip > 0 {
            cmd.arg(format!("--skip={skip}"));
        }
        cmd.arg(format!("-{count}"));
        cmd
    };

    let detached = detached_heads(repo);
    let output = command()
        .args(["--branches", "--remotes", "--tags"])
        .args(detached.iter().map(|oid| oid.to_string()))
        .output()
        .context("Failed to run git log")?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
    log::warn!("git log failed, reading from the refs that work: {}", said);

    let mut tips = readable_tips(repo);
    tips.extend(detached);
    if tips.is_empty() {
        anyhow::bail!("git log failed: {}", said);
    }
    let mut child = command()
        .arg("--stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run git log")?;
    // git reads every tip before it prints anything, so writing them all first
    // cannot stall.
    if let Some(mut stdin) = child.stdin.take() {
        for tip in &tips {
            // git left early; what it said is below.
            if writeln!(stdin, "{tip}").is_err() {
                break;
            }
        }
    }
    let output = child.wait_with_output().context("Failed to run git log")?;
    if !output.status.success() {
        anyhow::bail!(
            "git log failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The commits that branches, remote-tracking branches and tags lead to,
/// leaving out every ref that leads to none.
fn readable_tips(repo: &Repository) -> Vec<git2::Oid> {
    let Ok(references) = repo.references() else {
        return Vec::new();
    };
    let mut tips: Vec<git2::Oid> = references
        .flatten()
        .filter(|reference| reference.is_branch() || reference.is_remote() || reference.is_tag())
        .filter_map(|reference| reference.peel_to_commit().ok())
        .map(|commit| commit.id())
        .collect();
    tips.sort();
    tips.dedup();
    tips
}

/// Whether the commit list reaches `oid` once enough of it is loaded: whether
/// a branch, a remote-tracking branch, a tag or a detached HEAD leads to it,
/// which are the tips [`git_log`] reads from.
///
/// A commit only the reflog remembers is in no list however long, and paging
/// for one would read the whole history to find that out.
pub fn commit_is_in_history(repo_path: &Path, oid: git2::Oid) -> Result<bool> {
    let repo = Repository::open(repo_path)?;
    if repo.find_commit(oid).is_err() {
        return Ok(false);
    }
    let output = git_command()
        .current_dir(repo_path)
        .args(["for-each-ref", "--count=1", "--format=%(refname)"])
        .arg(format!("--contains={oid}"))
        .args(["refs/heads", "refs/remotes", "refs/tags"])
        .output()
        .context("Failed to run git for-each-ref")?;
    if !output.status.success() {
        anyhow::bail!(
            "git for-each-ref failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    if !output.stdout.is_empty() {
        return Ok(true);
    }
    for head in detached_heads(&repo) {
        if head == oid || repo.graph_descendant_of(head, oid)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Run `git log` for the commit list a refresh shows.
///
/// Uses the subprocess rather than a libgit2 revwalk for commit-graph
/// acceleration: libgit2's revwalk doesn't use
/// `.git/objects/info/commit-graph`, making it orders of magnitude slower on
/// large repos like the Linux kernel.
fn run_commit_log(
    repo: &Repository,
    repo_path: &Path,
    branches: &[BranchInfo],
    tags: &[TagInfo],
    limit: usize,
    author_filter: Option<&str>,
) -> Result<(Vec<CommitInfo>, bool)> {
    let t_log = std::time::Instant::now();
    let mut ref_map = HashMap::<git2::Oid, Vec<RefLabel>>::new();
    if let Ok(head) = repo.head() {
        if let Some(oid) = head.target() {
            ref_map.entry(oid).or_default().push(RefLabel::Head);
        }
    }
    for branch in branches {
        if let Some(oid) = branch.tip_oid {
            let label = if branch.is_remote {
                RefLabel::RemoteBranch(branch.name.clone())
            } else {
                RefLabel::LocalBranch(branch.name.clone())
            };
            ref_map.entry(oid).or_default().push(label);
        }
    }
    for tag in tags {
        ref_map
            .entry(tag.oid)
            .or_default()
            .push(RefLabel::Tag(tag.name.clone()));
    }

    let stdout = git_log(repo, repo_path, author_filter, 0, limit.saturating_add(1))?;
    let mut commits = parse_git_log_records(&stdout, &ref_map);
    // The subprocess requested one extra commit (`-{limit + 1}`); its
    // presence signals more history is available beyond the loaded window.
    let has_more = commits.len() > limit;
    commits.truncate(limit);

    log::debug!(
        "git log completed in {:?}: {} commits",
        t_log.elapsed(),
        commits.len()
    );
    Ok((commits, has_more))
}

/// The full message of `oid` in the repository at `repo_path`.
pub fn commit_message(repo_path: &Path, oid: git2::Oid) -> Result<String> {
    let repo = Repository::open(repo_path)?;
    let commit = repo.find_commit(oid)?;
    Ok(String::from_utf8_lossy(commit.message_bytes()).into_owned())
}

/// The loaded commits that no remote-tracking branch reaches.
fn compute_unpushed_commits(
    repo_path: &Path,
    commits: &[CommitInfo],
    has_remote: bool,
) -> Result<HashSet<git2::Oid>> {
    if commits.is_empty() {
        return Ok(HashSet::new());
    }
    if !has_remote {
        return Ok(commits.iter().map(|commit| commit.oid).collect());
    }
    let mut child = git_command()
        .current_dir(repo_path)
        .args(["rev-list", "--stdin", "--not", "--remotes"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to run git rev-list")?;
    if let Some(mut stdin) = child.stdin.take() {
        for commit in commits {
            if writeln!(stdin, "{}", commit.oid).is_err() {
                break;
            }
        }
    }
    let output = child
        .wait_with_output()
        .context("Failed to run git rev-list")?;
    if !output.status.success() {
        anyhow::bail!(
            "git rev-list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let loaded: HashSet<git2::Oid> = commits.iter().map(|commit| commit.oid).collect();
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| git2::Oid::from_str(line.trim()).ok())
        .filter(|oid| loaded.contains(oid))
        .collect())
}

/// Enrich a commit with is_signed and co_authors (deferred from the revwalk).
pub fn enrich_commit_info(repo_path: &Path, oid: git2::Oid) -> Result<(bool, Vec<Signature>)> {
    let repo = Repository::open(repo_path)?;
    let commit = repo.find_commit(oid)?;
    let is_signed = commit.header_field_bytes("gpgsig").is_ok();
    let raw_message = commit.message().unwrap_or("");
    let co_authors = extract_co_authors(raw_message);
    Ok((is_signed, co_authors))
}

use gpui::{AsyncApp, Context, Task, WeakEntity};

const FIRST_BATCH_SIZE: usize = 100;

/// The labels a page of history is drawn with: every branch tip as
/// `(tip, is_remote, name)` and every tag as `(commit, name)`.
#[derive(Clone, Default)]
pub(super) struct CommitLabels {
    pub branch_tips: Vec<(git2::Oid, bool, String)>,
    pub tag_tips: Vec<(git2::Oid, String)>,
}

impl CommitLabels {
    pub fn new(branches: &[BranchInfo], tags: &[TagInfo]) -> Self {
        Self {
            branch_tips: branches
                .iter()
                .filter_map(|b| b.tip_oid.map(|oid| (oid, b.is_remote, b.name.clone())))
                .collect(),
            tag_tips: tags.iter().map(|t| (t.oid, t.name.clone())).collect(),
        }
    }
}

/// What became of the first phase of a full refresh.
enum Phase1 {
    Applied,
    /// The project moved on to something else.
    Superseded,
    /// The project changed while the snapshot was gathered: gather again, with
    /// this request against this refresh generation.
    Overtaken(RefreshRequest, u64),
}

impl GitProject {
    /// How many commits a refresh loads: the configured limit, or the window
    /// the user has paged in when that is longer, so a refresh never takes
    /// back history the user asked for.
    pub(super) fn window_limit(&self) -> usize {
        normalize_commit_limit(self.recent_commits.len().max(self.commit_limit))
    }

    /// The full refresh of [`Self::refresh`], as the project stands now.
    fn full_refresh(&self) -> RefreshRequest {
        RefreshRequest {
            repo_path: self.repo_path.clone(),
            limit: self.window_limit(),
            first_batch: Some(FIRST_BATCH_SIZE.max(self.recent_commits.len())),
            // Honour an active "My Commits" filter so the load matches the
            // toggle instead of showing every author.
            author_filter: self.commit_author_filter.clone(),
            caches: self.refresh_caches.clone(),
            rescan_all: true,
            roots: Vec::new(),
        }
    }

    /// Refresh all state asynchronously on a background thread.
    ///
    /// When nothing has changed since the commit list on screen was loaded —
    /// typically a history restored from the previous run — the list is reused
    /// whole. Otherwise loading is two-phase: a first batch, never shorter than
    /// the list already shown, so the window is populated quickly without
    /// shrinking, then the rest of the window in the background.
    ///
    /// A failure is also kept (see [`Self::refresh_error`]) and reported as
    /// [`GitProjectEvent::RefreshFailed`], so callers need not show it.
    pub fn refresh(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        /// How often a refresh overtaken by another is gathered again before it
        /// leaves the rest to the watcher.
        const MAX_ATTEMPTS: usize = 3;

        self.commit_query_generation = self.commit_query_generation.wrapping_add(1);
        self.load_more_in_flight = false;
        let query_generation = self.commit_query_generation;
        let restore_history = self.commit_author_filter.is_none();
        let mut request = self.full_refresh();
        let mut refresh_generation = self.refresh_generation;
        let t = std::time::Instant::now();

        let work = self.track_background_work();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            // Held for both phases, so a caller waiting for the project to
            // settle waits for the remaining history too, not just the first
            // batch that made the window look populated.
            let _work = work;
            let mut attempt = 1;
            let (request, base, needs_more, labels) = loop {
                let (gathered, sent) = cx
                    .background_executor()
                    .spawn(async move {
                        if restore_history {
                            request.caches.restore_saved_history(&request.repo_path);
                        }
                        (request.gather(), request)
                    })
                    .await;
                request = sent;
                let data = match gathered {
                    Ok(data) => data,
                    Err(e) => {
                        cx.update(|cx| {
                            this.update(cx, |this, cx| {
                                if this.commit_query_generation == query_generation {
                                    this.refresh_failed(&e, cx);
                                }
                            })
                        })
                        .ok();
                        return Err(e);
                    }
                };

                let needs_more =
                    data.has_more_commits && data.recent_commits.len() < request.limit;
                let labels = CommitLabels::new(&data.branches, &data.tags);
                let base = data.recent_commits.clone();

                let outcome = cx.update(|cx| {
                    this.update(cx, |this, cx| {
                        if this.commit_query_generation != query_generation {
                            // A newer refresh or another filter took over; it
                            // may not read what this one had taken on.
                            this.refresh_caches.mark_dirty(Dirty {
                                repository: true,
                                ..data.covered
                            });
                            return Phase1::Superseded;
                        }
                        if this.refresh_generation != refresh_generation {
                            // An operation finished while this was gathered,
                            // and what it showed is newer.
                            this.refresh_caches.mark_dirty(data.covered);
                            if attempt >= MAX_ATTEMPTS {
                                this.refresh_caches.mark_everything_dirty();
                                return Phase1::Superseded;
                            }
                            return Phase1::Overtaken(
                                this.full_refresh(),
                                this.refresh_generation,
                            );
                        }
                        let reached_ui = t.elapsed();
                        this.apply_refresh_data(data);
                        log::info!(
                            "refresh phase 1 applied in {:?} ({:?} waiting for the UI thread): {} commits",
                            t.elapsed(),
                            reached_ui,
                            this.recent_commits.len()
                        );
                        cx.emit(GitProjectEvent::StatusChanged);
                        this.refresh_ahead_behind(cx);
                        cx.notify();
                        Phase1::Applied
                    })
                })?;
                match outcome {
                    Phase1::Applied => break (request, base, needs_more, labels),
                    Phase1::Superseded => return Ok(()),
                    Phase1::Overtaken(again, generation) => {
                        attempt += 1;
                        request = again;
                        refresh_generation = generation;
                    }
                }
            };
            if !needs_more {
                return Ok(());
            }

            // Phase 2: the rest of the window.
            let RefreshRequest {
                repo_path,
                limit,
                author_filter,
                caches,
                ..
            } = request;
            let page = limit - base.len();
            let page_base = base.clone();
            let (combined, has_more, unpushed) = cx
                .background_executor()
                .spawn(async move {
                    extend_commit_window(
                        &caches,
                        &repo_path,
                        &page_base,
                        page,
                        &labels,
                        author_filter.as_deref(),
                    )
                })
                .await?;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    // A refresh that replaced the list meanwhile loaded the
                    // whole window itself.
                    if this.commit_query_generation != query_generation
                        || !Arc::ptr_eq(&this.recent_commits, &base)
                    {
                        return;
                    }
                    this.set_commit_window(combined, unpushed, has_more);
                    log::info!(
                        "refresh phase 2 applied in {:?}: {} commits total",
                        t.elapsed(),
                        this.recent_commits.len()
                    );
                    cx.emit(GitProjectEvent::StatusChanged);
                    cx.notify();
                })
            })
        })
    }
}

/// Load `page` more commits after `base` and return the combined window.
/// Runs on a background thread: the list is copied here, not on the UI thread.
///
/// When `base` was the list kept under the current refs, the page continued it
/// exactly and nothing moved meanwhile, the combined window is what `git log`
/// would print for its length — so it becomes the list the next refresh
/// reuses, and is saved for the next run.
pub(super) fn extend_commit_window(
    caches: &RefreshCaches,
    repo_path: &Path,
    base: &Arc<Vec<CommitInfo>>,
    page: usize,
    labels: &CommitLabels,
    author_filter: Option<&str>,
) -> Result<(Arc<Vec<CommitInfo>>, bool, UnpushedCommits)> {
    let repo = Repository::open(repo_path)?;
    let key = history_key(
        &repo,
        history_cache::ref_state_fingerprint(&repo),
        author_filter,
    );
    let base_is_current = caches.holds_commit_log(key, base);

    let loaded = load_commit_page(
        repo_path,
        base.len(),
        base.last().map(|commit| commit.oid),
        page,
        labels,
        author_filter,
    )?;

    let mut seen: HashSet<git2::Oid> = base.iter().map(|commit| commit.oid).collect();
    let mut combined = Vec::with_capacity(base.len() + loaded.commits.len());
    combined.extend(base.iter().cloned());
    combined.extend(
        loaded
            .commits
            .into_iter()
            .filter(|commit| seen.insert(commit.oid)),
    );
    let combined = Arc::new(combined);
    let has_more = loaded.has_more;
    let has_remote = labels
        .branch_tips
        .iter()
        .any(|(_, is_remote, _)| *is_remote);
    let unpushed = caches.unpushed_commits(repo_path, key, &combined, has_remote);

    let unchanged = history_key(
        &repo,
        history_cache::ref_state_fingerprint(&repo),
        author_filter,
    ) == key;
    if base_is_current && loaded.anchored && unchanged {
        caches.keep_commit_log(key, combined.len(), &combined, has_more);
        if author_filter.is_none() {
            caches.save_history(
                &repo,
                &HistoryToSave {
                    history_key: key,
                    limit: combined.len(),
                    commits: &combined,
                    has_more_commits: has_more,
                    default_branch: caches.default_branch().as_deref(),
                },
            );
        }
    }
    Ok((combined, has_more, unpushed))
}

/// One page of history after the loaded window.
pub(super) struct CommitPage {
    pub commits: Vec<CommitInfo>,
    pub has_more: bool,
    /// Whether the page was found to start right after the cursor. When it
    /// was not — the cursor's commit is gone from history — the page starts at
    /// the same count instead, which keeps paging moving but may skip or
    /// repeat commits.
    pub anchored: bool,
}

/// Load the `limit` commits after the loaded window, without re-reading
/// branches, status or anything else.
///
/// `--skip` jumps to the last loaded commit (`after_oid`) so git prints only
/// the page, and the first record is checked to be that commit: a ref that
/// moved since the window was loaded shifts the order, and a page read at the
/// old offset would then skip or repeat commits. On a mismatch the window is
/// read again from the top and re-anchored on the cursor.
pub(super) fn load_commit_page(
    repo_path: &Path,
    already_loaded: usize,
    after_oid: Option<git2::Oid>,
    limit: usize,
    labels: &CommitLabels,
    author_filter: Option<&str>,
) -> Result<CommitPage> {
    let repo = Repository::open(repo_path)?;
    // Build ref-label map from the caller-supplied tips.
    let mut ref_map = HashMap::<git2::Oid, Vec<RefLabel>>::new();
    if let Some(oid) = repo.head().ok().and_then(|head| head.target()) {
        ref_map.entry(oid).or_default().push(RefLabel::Head);
    }
    for (oid, is_remote, name) in &labels.branch_tips {
        let label = if *is_remote {
            RefLabel::RemoteBranch(name.clone())
        } else {
            RefLabel::LocalBranch(name.clone())
        };
        ref_map.entry(*oid).or_default().push(label);
    }
    for (oid, name) in &labels.tag_tips {
        ref_map
            .entry(*oid)
            .or_default()
            .push(RefLabel::Tag(name.clone()));
    }

    let run_log = |skip: usize, count: usize| -> Result<Vec<CommitInfo>> {
        git_log(&repo, repo_path, author_filter, skip, count)
            .map(|stdout| parse_git_log_records(&stdout, &ref_map))
    };

    if let (Some(cursor), Some(skip)) = (after_oid, already_loaded.checked_sub(1)) {
        // The cursor, the page, and one more to tell whether history goes on.
        let mut parsed = run_log(skip, limit.saturating_add(2))?;
        if parsed.first().map(|commit| commit.oid) == Some(cursor) {
            parsed.remove(0);
            let has_more = parsed.len() > limit;
            parsed.truncate(limit);
            return Ok(CommitPage {
                commits: parsed,
                has_more,
                anchored: true,
            });
        }
        log::debug!("history moved under the loaded window; finding the cursor again");
    }

    // The loaded prefix plus this page plus one probe commit, re-anchored on
    // the cursor below. The prefix only needs to be long enough to reach the
    // cursor; it does not have to land exactly on it.
    let parsed = run_log(0, already_loaded.saturating_add(limit).saturating_add(1))?;
    let (start, anchored) = match after_oid {
        Some(cursor) => match parsed.iter().position(|c| c.oid == cursor) {
            Some(index) => (index + 1, true),
            // The cursor's commit is gone (its ref was rewritten or deleted):
            // fall back to the count so paging still makes forward progress.
            None => (already_loaded.min(parsed.len()), false),
        },
        None => (0, true),
    };
    let mut remaining = parsed;
    remaining.drain(..start);
    let has_more = remaining.len() > limit;
    remaining.truncate(limit);

    Ok(CommitPage {
        commits: remaining,
        has_more,
        anchored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_co_authors ───────────────────────────────────────────

    #[test]
    fn parse_single_co_author() {
        let message = "Fix a bug\n\nCo-Authored-By: Alice Smith <alice@example.com>";
        let (cleaned, authors) = parse_co_authors(message);
        assert_eq!(authors.len(), 1);
        assert_eq!(authors[0].name, "Alice Smith");
        assert_eq!(authors[0].email, "alice@example.com");
        assert_eq!(cleaned, "Fix a bug");
    }

    #[test]
    fn parse_multiple_co_authors() {
        let message = "Refactor module\n\n\
            Co-Authored-By: Alice <alice@example.com>\n\
            Co-Authored-By: Bob Jones <bob@example.com>";
        let (cleaned, authors) = parse_co_authors(message);
        assert_eq!(authors.len(), 2);
        assert_eq!(authors[0].name, "Alice");
        assert_eq!(authors[1].name, "Bob Jones");
        assert_eq!(cleaned, "Refactor module");
    }

    #[test]
    fn parse_duplicate_co_authors_once() {
        let message = "Subject\n\nCo-Authored-By: Claude Fable <noreply@anthropic.com>\nco-authored-by: claude fable <NOREPLY@ANTHROPIC.COM>";
        let (_, authors) = parse_co_authors(message);

        assert_eq!(authors.len(), 1);
        assert_eq!(authors[0].name, "Claude Fable");
        assert_eq!(authors[0].email, "noreply@anthropic.com");
    }

    #[test]
    fn parse_co_author_case_insensitive() {
        let message = "Fix\n\nco-authored-by: Alice <alice@example.com>";
        let (_, authors) = parse_co_authors(message);
        assert_eq!(authors.len(), 1);
        assert_eq!(authors[0].name, "Alice");
    }

    #[test]
    fn parse_no_co_authors() {
        let message = "Just a normal commit message\n\nWith a body.";
        let (cleaned, authors) = parse_co_authors(message);
        assert!(authors.is_empty());
        assert_eq!(cleaned, "Just a normal commit message\n\nWith a body.");
    }

    #[test]
    fn parse_co_author_missing_email() {
        let message = "Fix\n\nCo-Authored-By: Alice";
        let (cleaned, authors) = parse_co_authors(message);
        assert!(authors.is_empty());
        assert!(cleaned.contains("Co-Authored-By: Alice"));
    }

    #[test]
    fn parse_co_author_empty_name() {
        let message = "Fix\n\nCo-Authored-By: <alice@example.com>";
        let (_, authors) = parse_co_authors(message);
        assert!(authors.is_empty());
    }

    #[test]
    fn parse_co_author_empty_email() {
        let message = "Fix\n\nCo-Authored-By: Alice <>";
        let (_, authors) = parse_co_authors(message);
        assert!(authors.is_empty());
    }

    #[test]
    fn parse_co_author_empty_message() {
        let (cleaned, authors) = parse_co_authors("");
        assert!(authors.is_empty());
        assert_eq!(cleaned, "");
    }

    #[test]
    fn parse_co_author_preserves_body_lines() {
        let message = "Title\n\nBody line 1\nBody line 2\n\nCo-Authored-By: A <a@b.com>";
        let (cleaned, authors) = parse_co_authors(message);
        assert_eq!(authors.len(), 1);
        assert!(cleaned.contains("Body line 1"));
        assert!(cleaned.contains("Body line 2"));
    }

    #[test]
    fn a_mismatched_angle_bracket_is_skipped_not_a_panic() {
        assert!(extract_co_authors("Co-authored-by: A >a@b.com<").is_empty());
    }

    #[test]
    fn the_log_parser_carries_each_commits_co_authors() {
        let oid = "1111111111111111111111111111111111111111";
        let record = |body: &str| {
            format!(
                "{rs}{oid}{gs}1111111{gs}Ada{gs}ada@example.com{gs}Ada{gs}ada@example.com{gs}0{gs}{gs}Subject{gs}{body}{gs}",
                rs = LOG_RECORD_SEP,
                gs = LOG_FIELD_SEP,
            )
        };
        let stdout = format!(
            "{}{}",
            record("Body\n\nCo-authored-by: Claude <noreply@anthropic.com>"),
            record("")
        );
        let commits = parse_git_log_records(&stdout, &HashMap::new());
        assert_eq!(commits.len(), 2);
        assert_eq!(
            commits[0].co_authors,
            vec![Signature {
                name: "Claude".into(),
                email: "noreply@anthropic.com".into(),
            }]
        );
        assert_eq!(commits[0].message, "Subject\n\nBody");
        assert!(commits[1].co_authors.is_empty());
    }
}

// ── load_commit_page ─────────────────────────────────────────────

#[cfg(test)]
mod load_more_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn labels(tip: git2::Oid) -> CommitLabels {
        CommitLabels {
            branch_tips: vec![(tip, false, "main".to_string())],
            tag_tips: Vec::new(),
        }
    }

    fn page(repo: &TempRepo, loaded: usize, cursor: Option<git2::Oid>, limit: usize) -> CommitPage {
        load_commit_page(
            repo.path(),
            loaded,
            cursor,
            limit,
            &labels(repo.head_oid()),
            None,
        )
        .unwrap()
    }

    #[test]
    fn load_more_returns_next_page() {
        let repo = TempRepo::with_commits(5);
        // Page 1: first 3 commits.
        let page1 = page(&repo, 0, None, 3);
        assert_eq!(page1.commits.len(), 3);
        assert!(page1.has_more);
        // Page 2: skipped to the oldest loaded commit, take up to 2.
        let cursor = page1.commits.last().map(|c| c.oid);
        let page2 = page(&repo, 3, cursor, 2);
        // 5 commits total, 3 already loaded → 2 remaining, no more after that.
        assert_eq!(page2.commits.len(), 2);
        assert!(!page2.has_more);
        assert!(page2.anchored);
        // The page boundary is contiguous with no overlap or gap.
        let oids: Vec<_> = page1
            .commits
            .iter()
            .chain(page2.commits.iter())
            .map(|c| c.oid)
            .collect();
        let unique: std::collections::HashSet<_> = oids.iter().collect();
        assert_eq!(oids.len(), unique.len(), "no commit appears twice");
        assert_eq!(oids.len(), 5, "every commit is loaded exactly once");
    }

    #[test]
    fn a_skipped_page_matches_the_same_window_read_whole() {
        let repo = TempRepo::with_commits(8);
        let whole = page(&repo, 0, None, 8).commits;
        let first = page(&repo, 0, None, 3).commits;
        let rest = page(&repo, 3, first.last().map(|c| c.oid), 5).commits;
        let paged: Vec<_> = first.iter().chain(rest.iter()).map(|c| c.oid).collect();
        let read: Vec<_> = whole.iter().map(|c| c.oid).collect();
        assert_eq!(paged, read);
    }

    #[test]
    fn load_more_detects_has_more() {
        let repo = TempRepo::with_commits(5);
        // First page, limit 3 → should have more.
        let first = page(&repo, 0, None, 3);
        assert_eq!(first.commits.len(), 3);
        assert!(first.has_more);
    }

    #[test]
    fn load_more_empty_past_end() {
        let repo = TempRepo::with_commits(3);
        // Cursor at the oldest commit: nothing remains beyond it.
        let all = page(&repo, 0, None, 3);
        let cursor = all.commits.last().map(|c| c.oid);
        let rest = page(&repo, 3, cursor, 5);
        assert!(rest.commits.is_empty());
        assert!(!rest.has_more);
    }

    #[test]
    fn load_more_survives_ref_added_between_pages() {
        // Regression for BUG-40: a commit created between page loads must not
        // shift the boundary and skip a commit. The skip lands one commit
        // early, the first record is not the cursor, and the window is read
        // again and re-anchored on it.
        let repo = TempRepo::with_commits(5);
        let tip = repo.head_oid();

        let page1 = page(&repo, 0, None, 3);
        let cursor = page1.commits.last().map(|c| c.oid);

        // A new commit lands on main between the two page loads.
        repo.commit("commit 5");

        let page2 = page(&repo, 3, cursor, 5);
        assert!(page2.anchored, "the cursor is still in history");

        let loaded: std::collections::HashSet<_> = page1
            .commits
            .iter()
            .chain(page2.commits.iter())
            .map(|c| c.oid)
            .collect();
        assert!(loaded.contains(&tip), "boundary commit must not be skipped");
        assert_eq!(
            page1.commits.len() + page2.commits.len(),
            loaded.len(),
            "no commit is loaded twice"
        );
        // History is now the new commit, then the five the first page read
        // three of; the commit after the cursor is the fifth from the top.
        assert_eq!(
            page2.commits.first().map(|c| c.oid),
            page(&repo, 0, None, 6).commits.get(4).map(|c| c.oid),
            "the page starts right after the cursor"
        );
    }

    #[test]
    fn a_cursor_gone_from_history_still_makes_progress_unanchored() {
        let repo = TempRepo::with_commits(5);
        let stranger = git2::Oid::from_bytes(&[7; 20]).unwrap();
        let next = page(&repo, 2, Some(stranger), 2);
        assert!(!next.anchored);
        assert_eq!(next.commits.len(), 2, "paging still moves forward");
    }

    #[test]
    fn refresh_peels_annotated_tags_and_reads_remote_head() {
        let repo = TempRepo::with_commits(1);
        let tip = repo.head_oid();
        let git = repo.repo();
        let target = git.find_object(tip, None).unwrap();
        git.tag("v1", &target, &repo.signature(), "release", false)
            .unwrap();
        git.reference("refs/remotes/origin/main", tip, true, "test")
            .unwrap();
        git.reference_symbolic(
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            true,
            "test",
        )
        .unwrap();
        drop(target);

        let data = gather_refresh_data(repo.path(), 10).unwrap();
        assert_eq!(data.default_branch.as_deref(), Some("main"));
        assert!(data
            .tags
            .iter()
            .any(|tag| tag.name == "v1" && tag.oid == tip));
        let commit = data
            .recent_commits
            .iter()
            .find(|commit| commit.oid == tip)
            .unwrap();
        assert!(commit
            .refs
            .iter()
            .any(|label| matches!(label, RefLabel::Tag(name) if name == "v1")));
    }

    #[test]
    fn refresh_excludes_commits_reachable_only_from_stash_ref() {
        let repo = TempRepo::with_commits(1);
        let git = repo.repo();
        let tree_oid = git.index().unwrap().write_tree().unwrap();
        let stash_only = repo.commit_tree(None, "stash only", tree_oid, &[]);
        git.reference("refs/stash", stash_only, true, "test")
            .unwrap();

        let data = gather_refresh_data(repo.path(), 10).unwrap();
        assert!(!data
            .recent_commits
            .iter()
            .any(|commit| commit.oid == stash_only));
    }

    #[test]
    fn author_filter_treats_regex_characters_literally() {
        let repo = TempRepo::with_commits(1);
        let special = repo.commit_file_as(
            "Special",
            "person+tag@example.com",
            "special.txt",
            "special\n",
            "special",
        );

        let mut request = RefreshRequest::everything(repo.path().to_path_buf(), 10, Arc::default());
        request.author_filter = Some("person+tag@example.com".to_string());
        let data = request.gather().unwrap();
        assert_eq!(data.recent_commits.len(), 1);
        assert_eq!(data.recent_commits[0].oid, special);
    }

    #[test]
    fn commit_limit_is_clamped_to_safe_bounds() {
        assert_eq!(normalize_commit_limit(0), 1);
        assert_eq!(normalize_commit_limit(42), 42);
        assert_eq!(normalize_commit_limit(usize::MAX), MAX_COMMIT_LIMIT);
    }
}

// ── is_merged_into_main via graph_descendant_of ──────────────────
//
// graph_descendant_of(a, b) in libgit2 means:
//   "is b reachable from a by following parent pointers?"
//   i.e. "is a an ancestor of b?"
//
// To check "branch is merged into main":
//   We need: "is branch_tip an ancestor of main_tip?"
//   I.e., can we reach main_tip by following parent pointers from branch_tip?
//   Answer: graph_descendant_of(branch_tip, main_tip)

#[cfg(test)]
mod is_merged_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// The merged flags for local `branches`, given as `(name, tip)`.
    fn merged_flags_of(
        fixture: &TempRepo,
        branches: &[(&str, git2::Oid)],
        caches: &RefreshCaches,
    ) -> Vec<super::super::MergedFlags> {
        let infos: Vec<BranchInfo> = branches
            .iter()
            .map(|(name, tip)| BranchInfo {
                name: name.to_string(),
                is_head: false,
                is_remote: false,
                upstream: None,
                ahead: None,
                behind: None,
                tip_oid: Some(*tip),
                author_email: None,
                last_commit_time: None,
                is_merged_into_main: None,
                is_merged_into_head: None,
            })
            .collect();
        super::super::merged_flags_for_test(fixture.path(), fixture.repo(), &infos, caches)
    }

    #[test]
    fn merged_refs_are_read_by_full_name() {
        let parsed = super::super::parse_merged_refs(
            "refs/heads/main\nrefs/heads/feature/login\nrefs/heads/release\n\n",
        );
        let mut names: Vec<_> = parsed.into_iter().collect();
        names.sort();
        assert_eq!(names, ["feature/login", "main", "release"]);
    }

    #[test]
    fn anything_but_a_local_branch_in_merged_output_is_dropped() {
        let parsed = super::super::parse_merged_refs("refs/tags/v1\nrefs/remotes/origin/main\n");
        assert!(parsed.is_empty());
    }

    #[test]
    fn a_second_ask_with_nothing_moved_is_answered_from_the_cache() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();
        let a = commit(&fixture, "refs/heads/main", "A", None);
        let feature = commit(&fixture, "refs/heads/feature", "B", Some(a));
        repo.set_head("refs/heads/main").unwrap();
        let caches = Arc::new(RefreshCaches::default());
        let branches = [("main", a), ("feature", feature)];

        let first = merged_flags_of(&fixture, &branches, &caches);
        assert!(caches.graph_answers().merged.contains_key(&(feature, a)));

        // Poison the remembered answer: if git were asked again, the real
        // answer (not merged) would overwrite it.
        caches.graph_answers().merged.insert((feature, a), true);
        let second = merged_flags_of(&fixture, &branches, &caches);
        let into_main = |flags: &[super::super::MergedFlags]| {
            flags
                .iter()
                .find(|(name, ..)| name == "feature")
                .and_then(|(_, _, into_main, _)| *into_main)
        };
        assert_eq!(into_main(&first), Some(false));
        assert_eq!(
            into_main(&second),
            Some(true),
            "no fresh question was asked"
        );
    }

    fn empty_tree_oid(repo: &Repository) -> git2::Oid {
        repo.index().unwrap().write_tree().unwrap()
    }

    /// Commit an empty tree onto an arbitrary ref, which is how these tests
    /// draw a topology without caring about file contents.
    fn commit(
        fixture: &TempRepo,
        refname: &str,
        message: &str,
        parent: Option<git2::Oid>,
    ) -> git2::Oid {
        let repo = fixture.repo();
        let tree_oid = empty_tree_oid(repo);
        fixture.commit_tree(
            Some(refname),
            message,
            tree_oid,
            &parent.into_iter().collect::<Vec<_>>(),
        )
    }

    fn merge(fixture: &TempRepo, into_ref: &str, from_ref: &str, message: &str) -> git2::Oid {
        let repo = fixture.repo();
        let tree_oid = empty_tree_oid(repo);
        let main = repo
            .revparse_single(into_ref)
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id();
        let branch = repo
            .revparse_single(from_ref)
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id();
        fixture.commit_tree(Some(into_ref), message, tree_oid, &[main, branch])
    }

    /// Repo structure:
    ///   A (main, branch)
    /// After: A --- M (main, merged)
    ///                 \
    ///                  B (branch)
    /// merge_base(branch_tip=B, main_tip=M) should equal B (B is ancestor of M).
    #[test]
    fn branch_merged_into_main_returns_true() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();

        let a = commit(&fixture, "refs/heads/main", "A", None);
        let b = commit(&fixture, "refs/heads/branch", "B", Some(a));
        let m = merge(&fixture, "refs/heads/main", "refs/heads/branch", "Merge");

        // Verify B is a parent of M
        let m_commit = repo.find_commit(m).unwrap();
        let m_parents: Vec<_> = m_commit.parent_ids().collect();
        assert!(m_parents.contains(&b), "B should be a parent of M");

        // is_merged = merge_base(branch_tip, main_tip) == branch_tip
        let mb = repo.merge_base(b, m).unwrap();
        assert_eq!(mb, b, "merge_base(branch=B, main=M) should equal B");
    }

    /// Repo structure:
    ///   A --- C (main, diverged)
    ///    \
    ///     B (branch, never merged)
    /// merge_base(branch_tip=B, main_tip=C) should NOT equal B.
    #[test]
    fn branch_not_merged_returns_false() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();

        let a = commit(&fixture, "refs/heads/main", "A", None);
        let b = commit(&fixture, "refs/heads/branch", "B", Some(a));
        let c = commit(&fixture, "refs/heads/main", "C", Some(a));

        let mb = repo.merge_base(b, c).unwrap();
        assert_ne!(
            mb, b,
            "merge_base(branch=B, main=C) should NOT equal B for diverged branches"
        );
    }

    /// Repo structure (fast-forward):
    ///   A (both main and branch)
    /// Then branch advances:
    ///   A --- B (branch)
    /// (main still at A)
    /// After fast-forward of main to branch tip B:
    ///   A --- B (main, branch — same commit)
    /// merge_base(branch_tip=B, main_tip=B) == B (same commit).
    #[test]
    fn fast_forward_merged_returns_true() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();

        let a = commit(&fixture, "refs/heads/main", "A", None);
        // Create branch at A (same as main)
        repo.branch("branch", &repo.find_commit(a).unwrap(), false)
            .unwrap();
        // Advance branch to B
        let b = commit(&fixture, "refs/heads/branch", "B", Some(a));

        // Fast-forward: move main ref to branch tip
        let mut main_ref = repo.find_reference("refs/heads/main").unwrap();
        main_ref
            .set_target(b, "fast-forward main to branch")
            .unwrap();

        let main_tip = repo
            .revparse_single("refs/heads/main")
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id();
        // Both point to B now
        assert_eq!(main_tip, b, "main should now point to B");

        // is_merged = merge_base(branch_tip, main_tip) == branch_tip
        // When both point to the same commit, merge_base equals that commit
        let mb = repo.merge_base(b, main_tip).unwrap();
        assert_eq!(mb, b, "merge_base of same commit should equal that commit");
    }

    /// Repo structure:
    ///   A --- B --- C (main advanced after branch split)
    ///    \
    ///     D (branch, still at D)
    /// This is the key bug scenario: main advanced past the branch commit,
    /// but the branch was never merged into main.
    /// merge_base(branch_tip=D, main_tip=C) should NOT equal D.
    #[test]
    fn main_advanced_after_branch_returns_false() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();

        let a = commit(&fixture, "refs/heads/main", "A", None);
        let d = commit(&fixture, "refs/heads/branch", "D", Some(a));
        let _b = commit(&fixture, "refs/heads/main", "B", Some(a));
        let c = commit(
            &fixture,
            "refs/heads/main",
            "C",
            Some(
                repo.revparse_single("refs/heads/main")
                    .unwrap()
                    .peel_to_commit()
                    .unwrap()
                    .id(),
            ),
        );

        // branch still at D, main at C. D is NOT an ancestor of C.
        let mb = repo.merge_base(d, c).unwrap();
        assert_ne!(
            mb, d,
            "merge_base(branch=D, main=C) should NOT equal D when main advanced independently"
        );
    }

    #[test]
    fn merged_status_is_computed_against_current_branch() {
        let fixture = TempRepo::init();
        let repo = fixture.repo();

        let a = commit(&fixture, "refs/heads/main", "A", None);
        let feature_tip = commit(&fixture, "refs/heads/feature", "B", Some(a));
        let diverged_tip = commit(&fixture, "refs/heads/diverged", "D", Some(a));
        repo.set_head("refs/heads/feature").unwrap();

        let branches = vec![
            ("main", a),
            ("feature", feature_tip),
            ("diverged", diverged_tip),
        ];
        let flags = merged_flags_of(&fixture, &branches, &RefreshCaches::default());
        let flag = |wanted: &str| {
            flags
                .iter()
                .find(|(name, _, _, _)| name == wanted)
                .map(|(_, _, _, into_head)| *into_head)
                .unwrap()
        };

        assert_eq!(
            flag("main"),
            Some(true),
            "main is an ancestor of the checked-out feature"
        );
        assert_eq!(
            flag("diverged"),
            Some(false),
            "a branch that diverged before HEAD is not merged into it"
        );
        assert_eq!(
            flag("feature"),
            Some(true),
            "the checked-out branch is trivially merged into itself"
        );
    }

    #[test]
    fn the_gather_leaves_merged_flags_for_the_deferred_pass() {
        // The flags are what made opening a repository slow, so the snapshot
        // must not compute them. `None` is the signal that they are unknown
        // rather than false, which is what stops `apply_refresh_data` blanking
        // a previously computed value.
        let fixture = TempRepo::init();
        let a = commit(&fixture, "refs/heads/main", "A", None);
        let _feature = commit(&fixture, "refs/heads/feature", "B", Some(a));

        let data = gather_refresh_data(fixture.path(), 100).unwrap();
        assert!(
            data.branches
                .iter()
                .all(|branch| branch.is_merged_into_main.is_none()
                    && branch.is_merged_into_head.is_none()),
            "the snapshot must not walk history for these"
        );
    }

    #[test]
    fn a_repository_with_no_trunk_reports_unknown_rather_than_unmerged() {
        // The trunk here is `develop`, which is not one of the names
        // `merged_flags` looks for. There is no answer to "is this merged into
        // main", and saying `false` would have the branch health panel offer
        // every branch up for deletion as unmerged.
        let fixture = TempRepo::init();
        let repo = fixture.repo();
        let a = commit(&fixture, "refs/heads/develop", "A", None);
        let feature_tip = commit(&fixture, "refs/heads/feature", "B", Some(a));
        repo.set_head("refs/heads/develop").unwrap();

        let branches = vec![("develop", a), ("feature", feature_tip)];
        let flags = merged_flags_of(&fixture, &branches, &RefreshCaches::default());

        for (name, _, into_main, _) in &flags {
            assert_eq!(
                *into_main, None,
                "{name} has no trunk to be measured against, so the flag is unknown"
            );
        }
    }

    #[test]
    fn an_unreachable_branch_is_reported_as_unmerged_not_unknown() {
        // The counterpart to the test above: here the walk *did* run and the
        // tip genuinely is not in it. That is an answer, and it must not be
        // flattened into the same `None` as "could not ask".
        let fixture = TempRepo::init();
        let repo = fixture.repo();
        let a = commit(&fixture, "refs/heads/main", "A", None);
        let orphan = commit(&fixture, "refs/heads/orphan", "unrelated", None);
        repo.set_head("refs/heads/main").unwrap();

        let branches = vec![("main", a), ("orphan", orphan)];
        let flags = merged_flags_of(&fixture, &branches, &RefreshCaches::default());
        let into_main = |wanted: &str| {
            flags
                .iter()
                .find(|(name, _, _, _)| name == wanted)
                .map(|(_, _, into_main, _)| *into_main)
                .unwrap()
        };

        assert_eq!(into_main("main"), Some(true));
        assert_eq!(
            into_main("orphan"),
            Some(false),
            "a root commit with no path to main is answerably not merged"
        );
    }
}

// ── gather_worktrees ─────────────────────────────────────────────

#[cfg(test)]
mod worktree_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// Add a linked worktree checked out on a new branch, returning its path.
    fn add_worktree(fixture: &TempRepo, name: &str) -> PathBuf {
        let repo = fixture.repo();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch(name, &head, false).unwrap();
        let path = fixture.path().join(name);
        let reference = repo
            .find_reference(&format!("refs/heads/{}", name))
            .unwrap();
        let mut opts = git2::WorktreeAddOptions::new();
        opts.reference(Some(&reference));
        repo.worktree(name, &path, Some(&opts)).unwrap();
        path
    }

    fn find<'a>(worktrees: &'a [WorktreeInfo], name: &str) -> &'a WorktreeInfo {
        worktrees
            .iter()
            .find(|worktree| worktree.name == name)
            .unwrap_or_else(|| panic!("no worktree named {name}"))
    }

    #[test]
    fn main_repo_lists_itself_and_its_linked_worktrees() {
        let fixture = TempRepo::with_commits(1);
        add_worktree(&fixture, "feature");

        let worktrees = gather_worktrees(fixture.repo());

        assert_eq!(worktrees.len(), 2, "{worktrees:?}");
        assert!(worktrees[0].is_current, "the current worktree sorts first");
        assert_eq!(
            find(&worktrees, "feature").branch.as_deref(),
            Some("feature")
        );
        assert_eq!(
            worktrees.iter().filter(|w| w.is_current).count(),
            1,
            "exactly one worktree is current"
        );
    }

    #[test]
    fn a_worktree_whose_directory_was_deleted_is_missing() {
        let fixture = TempRepo::with_commits(1);
        let path = add_worktree(&fixture, "gone");
        add_worktree(&fixture, "kept");
        std::fs::remove_dir_all(&path).unwrap();

        let worktrees = gather_worktrees(fixture.repo());

        assert!(find(&worktrees, "gone").is_missing);
        assert!(!find(&worktrees, "kept").is_missing);
        assert!(!worktrees[0].is_missing);
    }

    #[test]
    fn a_refresh_dates_each_worktree_by_its_newest_edit() {
        let fixture = TempRepo::with_commits(1);
        let path = add_worktree(&fixture, "agent");
        std::fs::write(path.join("new.txt"), "edited").unwrap();
        let missing = add_worktree(&fixture, "missing");
        std::fs::remove_dir_all(&missing).unwrap();

        let data = gather_refresh_data(fixture.path(), 10).unwrap();

        let agent = find(&data.worktrees, "agent");
        let edited = agent.last_modified.expect("an edited checkout has a date");
        assert!((chrono::Utc::now().timestamp() - edited).abs() < 120);
        let gone = find(&data.worktrees, "missing");
        assert!(gone.is_missing && gone.status.is_none() && gone.last_modified.is_none());
    }

    /// Opening rgitui on a linked worktree used to list that worktree twice —
    /// once as `repo.workdir()` and again from the registry — while the main
    /// checkout had no row at all.
    #[test]
    fn opening_a_linked_worktree_lists_each_checkout_once() {
        let fixture = TempRepo::with_commits(1);
        let worktree_path = add_worktree(&fixture, "feature");
        let linked = Repository::open(&worktree_path).unwrap();

        let worktrees = gather_worktrees(&linked);

        assert_eq!(worktrees.len(), 2, "{worktrees:?}");
        let identities: HashSet<PathBuf> = worktrees
            .iter()
            .map(|worktree| worktree_identity(&worktree.path))
            .collect();
        assert_eq!(identities.len(), 2, "no checkout is listed twice");
        assert!(
            identities.contains(&worktree_identity(fixture.path())),
            "the main checkout is present"
        );
        assert!(find(&worktrees, "feature").is_current);
    }

    /// `shorthand()` reports a short OID on a detached HEAD, which must not
    /// reach the UI as if it were a branch name.
    #[test]
    fn detached_head_reports_no_branch() {
        let fixture = TempRepo::with_commits(2);
        fixture
            .repo()
            .set_head_detached(fixture.head_oid())
            .unwrap();

        let worktrees = gather_worktrees(fixture.repo());

        let current = worktrees.iter().find(|w| w.is_current).unwrap();
        assert!(current.head_detached);
        assert_eq!(current.branch, None);
        assert_eq!(current.head_oid, Some(fixture.head_oid()));
    }
}

// ── previous_branch ──────────────────────────────────────────────

#[cfg(test)]
mod previous_branch_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn switch_to(fixture: &TempRepo, branch: &str) {
        fixture
            .repo()
            .set_head(&format!("refs/heads/{branch}"))
            .unwrap();
    }

    #[test]
    fn checkout_source_reads_the_branch_or_commit_moved_away_from() {
        assert_eq!(
            checkout_source("checkout: moving from main to feature"),
            Some("main")
        );
        assert_eq!(
            checkout_source("checkout: moving from 1a2b3c4d to main"),
            Some("1a2b3c4d")
        );
        assert_eq!(
            checkout_source("checkout: moving from feature/to-do to main"),
            Some("feature/to-do")
        );
        assert_eq!(checkout_source("commit: add a file"), None);
        assert_eq!(checkout_source("checkout: moving from  to main"), None);
    }

    #[test]
    fn detaching_remembers_the_branch_it_left() {
        let fixture = TempRepo::with_commits(2);
        fixture
            .repo()
            .set_head_detached(fixture.head_oid())
            .unwrap();

        assert_eq!(
            previous_branch(fixture.repo(), None).as_deref(),
            Some(TempRepo::DEFAULT_BRANCH)
        );
    }

    #[test]
    fn stepping_between_detached_commits_still_finds_the_branch() {
        let fixture = TempRepo::with_commits(3);
        let repo = fixture.repo();
        let head = fixture.head_oid();
        let parent = repo.find_commit(head).unwrap().parent_id(0).unwrap();
        repo.set_head_detached(head).unwrap();
        repo.set_head_detached(parent).unwrap();

        assert_eq!(
            previous_branch(repo, None).as_deref(),
            Some(TempRepo::DEFAULT_BRANCH)
        );
    }

    #[test]
    fn on_a_branch_it_is_the_one_switched_from() {
        let fixture = TempRepo::with_commits(1);
        fixture.branch("feature");
        switch_to(&fixture, "feature");

        assert_eq!(
            previous_branch(fixture.repo(), Some("feature")).as_deref(),
            Some(TempRepo::DEFAULT_BRANCH)
        );
    }

    #[test]
    fn the_current_branch_is_never_the_previous_one() {
        let fixture = TempRepo::with_commits(1);
        fixture.branch("feature");
        switch_to(&fixture, "feature");
        switch_to(&fixture, TempRepo::DEFAULT_BRANCH);
        switch_to(&fixture, "feature");

        assert_eq!(
            previous_branch(fixture.repo(), Some("feature")).as_deref(),
            Some(TempRepo::DEFAULT_BRANCH)
        );
    }

    #[test]
    fn a_deleted_branch_is_passed_over() {
        let fixture = TempRepo::with_commits(1);
        fixture.branch("feature");
        fixture.branch("topic");
        switch_to(&fixture, "topic");
        switch_to(&fixture, "feature");
        fixture
            .repo()
            .set_head_detached(fixture.head_oid())
            .unwrap();
        fixture
            .repo()
            .find_branch("feature", git2::BranchType::Local)
            .unwrap()
            .delete()
            .unwrap();

        assert_eq!(
            previous_branch(fixture.repo(), None).as_deref(),
            Some("topic")
        );
    }

    #[test]
    fn a_repository_never_switched_has_no_previous_branch() {
        let fixture = TempRepo::with_commits(2);
        assert_eq!(
            previous_branch(fixture.repo(), Some(TempRepo::DEFAULT_BRANCH)),
            None
        );
    }

    /// `head_branch` used to be `shorthand()`, which is the literal `HEAD` on a
    /// detached HEAD — so the title bar named a branch called HEAD and Rename
    /// Branch offered to rename it.
    #[test]
    fn a_detached_refresh_reports_no_branch_and_where_to_return() {
        let fixture = TempRepo::with_commits(2);
        fixture
            .repo()
            .set_head_detached(fixture.head_oid())
            .unwrap();

        let data = gather_refresh_data(fixture.path(), 50).unwrap();

        assert!(data.head_detached);
        assert_eq!(data.head_branch, None);
        assert_eq!(
            data.previous_branch.as_deref(),
            Some(TempRepo::DEFAULT_BRANCH)
        );
    }
}

// ── compute_working_tree_status ──────────────────────────────────

#[cfg(test)]
mod working_tree_status_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// One staged edit (two lines added, one removed) and one unstaged edit
    /// (one line added) on top of a committed three-line file.
    fn repo_with_staged_and_unstaged_edits() -> TempRepo {
        let fixture = TempRepo::init();
        fixture.commit_file("notes.txt", "one\ntwo\nthree\n", "Add notes");
        fixture.write_file("notes.txt", "one\nthree\nfour\nfive\n");
        fixture.stage("notes.txt");
        fixture.write_file("notes.txt", "one\nthree\nfour\nfive\nsix\n");
        fixture
    }

    fn line_counts(files: &[FileStatus]) -> Vec<(usize, usize)> {
        files
            .iter()
            .map(|file| (file.additions, file.deletions))
            .collect()
    }

    #[test]
    fn line_counts_are_left_at_zero_unless_asked_for() {
        let fixture = repo_with_staged_and_unstaged_edits();

        let status = compute_working_tree_status(fixture.path(), None, false).unwrap();

        assert_eq!(line_counts(&status.staged), vec![(0, 0)]);
        assert_eq!(line_counts(&status.unstaged), vec![(0, 0)]);
    }

    #[test]
    fn line_counts_are_filled_in_when_asked_for() {
        let fixture = repo_with_staged_and_unstaged_edits();

        let status = compute_working_tree_status(fixture.path(), None, true).unwrap();

        assert_eq!(line_counts(&status.staged), vec![(2, 1)]);
        assert_eq!(line_counts(&status.unstaged), vec![(1, 0)]);
    }

    /// Turning the counts on must not be answered from a cache entry made while
    /// they were off, which would keep showing zeros until the files changed.
    #[test]
    fn turning_line_counts_on_bypasses_a_status_cached_without_them() {
        let fixture = repo_with_staged_and_unstaged_edits();
        let cache = Mutex::new(WorktreeStatusCache::new());

        let without = compute_working_tree_status(fixture.path(), Some(&cache), false).unwrap();
        let with = compute_working_tree_status(fixture.path(), Some(&cache), true).unwrap();

        assert_eq!(line_counts(&without.staged), vec![(0, 0)]);
        assert_eq!(line_counts(&with.staged), vec![(2, 1)]);
        assert_eq!(line_counts(&with.unstaged), vec![(1, 0)]);
    }

    /// The status a cached refresh reports, line counts included.
    fn cached_status(
        fixture: &TempRepo,
        cache: &Mutex<WorktreeStatusCache>,
    ) -> Arc<WorkingTreeStatus> {
        compute_working_tree_status(fixture.path(), Some(cache), true).unwrap()
    }

    /// Without line counts nothing would be saved by a fingerprint, so none
    /// is taken: no file contents are read after the status walk.
    #[test]
    fn without_line_counts_no_fingerprint_is_taken() {
        let fixture = repo_with_staged_and_unstaged_edits();
        let cache = Mutex::new(WorktreeStatusCache::new());

        compute_working_tree_status(fixture.path(), Some(&cache), false).unwrap();

        let entries = cache.lock().unwrap();
        let cached = entries.get(fixture.path()).expect("the status is cached");
        assert_eq!(cached.fingerprint, None);
        assert!(!cached.line_stats);
    }

    fn reset_to(fixture: &TempRepo, commit: git2::Oid, kind: git2::ResetType) {
        let repo = fixture.repo();
        let target = repo.find_object(commit, None).unwrap();
        repo.reset(&target, kind, None).unwrap();
    }

    /// The fingerprint has to hold still while the working tree does, or every
    /// refresh would miss the cache and diff every changed file again.
    #[test]
    fn an_untouched_working_tree_keeps_its_cache_entry() {
        let fixture = repo_with_staged_and_unstaged_edits();
        fixture.write_file("draft.txt", "one\n");
        let cache = Mutex::new(WorktreeStatusCache::new());
        let cached_fingerprint = || {
            let entries = cache.lock().unwrap();
            entries
                .get(fixture.path())
                .and_then(|cached| cached.fingerprint)
        };

        cached_status(&fixture, &cache);
        let first = cached_fingerprint();
        cached_status(&fixture, &cache);

        assert!(first.is_some());
        assert_eq!(cached_fingerprint(), first);
    }

    /// An untracked file stays untracked however it is edited, so neither its
    /// path nor its status flags move: only its contents tell the edits apart.
    #[test]
    fn editing_an_untracked_file_refreshes_its_cached_line_count() {
        let fixture = TempRepo::init();
        let cache = Mutex::new(WorktreeStatusCache::new());

        fixture.write_file("draft.txt", "one\n");
        let before = cached_status(&fixture, &cache);
        fixture.write_file("draft.txt", "one\ntwo\nthree\n");
        let after = cached_status(&fixture, &cache);

        assert_eq!(line_counts(&before.unstaged), vec![(1, 0)]);
        assert_eq!(line_counts(&after.unstaged), vec![(3, 0)]);
    }

    /// A soft reset moves `HEAD` and nothing else: the staged file keeps its
    /// index blob and its flags, but is now measured against a different commit.
    #[test]
    fn moving_head_under_a_staged_file_refreshes_its_cached_line_count() {
        let fixture = TempRepo::init();
        let first = fixture.commit_file("notes.txt", "one\n", "Add notes");
        fixture.commit_file("notes.txt", "one\ntwo\n", "Extend notes");
        fixture.write_file("notes.txt", "one\ntwo\nthree\n");
        fixture.stage("notes.txt");
        let cache = Mutex::new(WorktreeStatusCache::new());

        let before = cached_status(&fixture, &cache);
        reset_to(&fixture, first, git2::ResetType::Soft);
        let after = cached_status(&fixture, &cache);

        assert_eq!(line_counts(&before.staged), vec![(1, 0)]);
        assert_eq!(line_counts(&after.staged), vec![(2, 0)]);
    }

    /// A mixed reset rewrites the index entry beneath an unstaged edit while the
    /// file on disk, and with it the flags, size and mtime, stays as it was.
    #[test]
    fn moving_the_index_under_an_unstaged_file_refreshes_its_cached_line_count() {
        let fixture = TempRepo::init();
        let first = fixture.commit_file("notes.txt", "one\n", "Add notes");
        fixture.commit_file("notes.txt", "one\ntwo\n", "Extend notes");
        fixture.write_file("notes.txt", "one\ntwo\nthree\n");
        let cache = Mutex::new(WorktreeStatusCache::new());

        let before = cached_status(&fixture, &cache);
        reset_to(&fixture, first, git2::ResetType::Mixed);
        let after = cached_status(&fixture, &cache);

        assert_eq!(line_counts(&before.unstaged), vec![(1, 0)]);
        assert_eq!(line_counts(&after.unstaged), vec![(2, 0)]);
    }
}

#[cfg(test)]
mod commit_log_reuse_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// A refresh like the watcher's: only what is dirty is walked again.
    fn request(repo: &TempRepo, caches: &Arc<RefreshCaches>, limit: usize) -> RefreshRequest {
        RefreshRequest {
            repo_path: repo.path().to_path_buf(),
            limit,
            first_batch: None,
            author_filter: None,
            caches: caches.clone(),
            rescan_all: false,
            roots: Vec::new(),
        }
    }

    fn gather(repo: &TempRepo, caches: &Arc<RefreshCaches>, limit: usize) -> RefreshData {
        request(repo, caches, limit).gather().unwrap()
    }

    #[test]
    fn a_list_that_reached_the_end_serves_any_longer_limit() {
        // Same key and limit: always.
        assert!(commit_log_serves(1, 100, 100, true, 1, 100));
        // The whole history, 40 commits, loaded with a limit of 100: a limit
        // of 1,000 would print the same 40.
        assert!(commit_log_serves(1, 100, 40, false, 1, 1_000));
        // But not a shorter one, which would print fewer.
        assert!(!commit_log_serves(1, 100, 40, false, 1, 20));
        // A list cut short by its limit says nothing about a longer one.
        assert!(!commit_log_serves(1, 100, 100, true, 1, 1_000));
        // Nor does any list under another key.
        assert!(!commit_log_serves(1, 100, 100, true, 2, 100));
    }

    #[test]
    fn a_refresh_with_no_ref_moved_reuses_the_commit_list() {
        let repo = TempRepo::with_commits(3);
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 10);

        // A working-tree edit is what wakes the watcher, and moves no ref.
        repo.write_file("edited.txt", "changed\n");
        caches.mark_root_dirty(repo.path());
        let second = gather(&repo, &caches, 10);

        assert!(Arc::ptr_eq(&first.recent_commits, &second.recent_commits));
        assert_eq!(second.has_more_commits, first.has_more_commits);
        assert_eq!(second.status.unstaged.len(), 1, "status is still fresh");
    }

    /// The watcher and git's worktree list do not always spell a checkout the
    /// same way. A mark written one way must still reach the checkout listed
    /// the other way, or its status is never read again.
    #[test]
    fn a_mark_spelled_differently_still_reaches_its_checkout() {
        let repo = TempRepo::with_commits(1);
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);

        repo.write_file(
            "edited.txt",
            "changed
",
        );
        caches.mark_root_dirty(&repo.path().join("."));
        let second = gather(&repo, &caches, 10);

        assert_eq!(second.status.unstaged.len(), 1);
    }

    #[test]
    fn a_file_edit_reuses_the_branch_and_worktree_lists() {
        let repo = TempRepo::with_commits(2);
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);
        let refs_before = lock(&caches.refs).clone().unwrap();

        repo.write_file("edited.txt", "changed\n");
        caches.mark_root_dirty(repo.path());
        gather(&repo, &caches, 10);

        let refs_after = lock(&caches.refs).clone().unwrap();
        assert!(
            Arc::ptr_eq(&refs_before, &refs_after),
            "nothing was re-read"
        );
    }

    #[test]
    fn the_refs_key_moves_with_branches_stashes_and_worktrees_only() {
        let repo = TempRepo::with_commits(2);
        let key = || {
            let git = repo.repo();
            refs_state_key(git, history_cache::ref_state_fingerprint(git))
        };
        let initial = key();

        repo.write_file("edited.txt", "changed\n");
        repo.stage("edited.txt");
        assert_eq!(key(), initial, "an edit or a staged file moves no ref");

        repo.branch("topic");
        let with_branch = key();
        assert_ne!(with_branch, initial);

        let linked = tempfile::TempDir::new().unwrap();
        repo.repo()
            .worktree("linked", &linked.path().join("linked"), None)
            .unwrap();
        assert_ne!(
            key(),
            with_branch,
            "a new worktree is a new checkout to list"
        );
    }

    /// A change in one worktree walks that worktree. Every other checkout's
    /// status is the one already held.
    #[test]
    fn a_change_in_one_worktree_does_not_rescan_another() {
        let repo = TempRepo::with_commits(1);
        let elsewhere = tempfile::TempDir::new().unwrap();
        let linked_path = elsewhere.path().join("linked");
        repo.repo().worktree("linked", &linked_path, None).unwrap();
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 10);
        let status_of = |data: &RefreshData, linked: bool| {
            data.worktrees
                .iter()
                .find(|worktree| worktree.is_current != linked)
                .and_then(|worktree| worktree.status.clone())
                .expect("every checkout has a status")
        };

        repo.write_file("edited.txt", "changed\n");
        caches.mark_root_dirty(repo.path());
        let second = gather(&repo, &caches, 10);

        assert!(
            Arc::ptr_eq(&status_of(&first, true), &status_of(&second, true)),
            "the linked worktree was not walked again"
        );
        assert!(!Arc::ptr_eq(
            &status_of(&first, false),
            &status_of(&second, false)
        ));
        assert_eq!(status_of(&second, false).unstaged.len(), 1);
    }

    /// Staging in a linked worktree that nobody watches moves its index, which
    /// the next refresh sees in the git directory and walks it for.
    #[test]
    fn a_moved_index_in_an_unwatched_worktree_is_walked() {
        let repo = TempRepo::with_commits(1);
        let elsewhere = tempfile::TempDir::new().unwrap();
        let linked_path = elsewhere.path().join("linked");
        repo.repo().worktree("linked", &linked_path, None).unwrap();
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);

        std::fs::write(linked_path.join("new.txt"), "new\n").unwrap();
        let linked = Repository::open(&linked_path).unwrap();
        let mut index = linked.index().unwrap();
        index.add_path(Path::new("new.txt")).unwrap();
        index.write().unwrap();

        let data = gather(&repo, &caches, 10);
        let linked_status = data
            .worktrees
            .iter()
            .find(|worktree| !worktree.is_current)
            .and_then(|worktree| worktree.status.clone())
            .unwrap();
        assert_eq!(linked_status.staged.len(), 1);
    }

    #[test]
    fn a_removed_worktree_s_status_is_dropped_from_the_cache() {
        let repo = TempRepo::with_commits(1);
        let elsewhere = tempfile::TempDir::new().unwrap();
        let linked_path = elsewhere.path().join("linked");
        repo.repo().worktree("linked", &linked_path, None).unwrap();
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);
        assert_eq!(lock(&caches.worktree_status).len(), 2);

        std::fs::remove_dir_all(&linked_path).unwrap();
        repo.repo()
            .find_worktree("linked")
            .unwrap()
            .prune(Some(git2::WorktreePruneOptions::new().valid(true)))
            .unwrap();
        gather(&repo, &caches, 10);

        assert_eq!(lock(&caches.worktree_status).len(), 1);
    }

    #[test]
    fn a_failed_gather_hands_its_changes_back() {
        let repo = TempRepo::with_commits(1);
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);
        caches.mark_root_dirty(repo.path());

        let head = repo.repo().path().join("HEAD");
        let moved = repo.repo().path().join("HEAD.moved");
        std::fs::rename(&head, &moved).unwrap();
        assert!(request(&repo, &caches, 10).gather().is_err());
        std::fs::rename(&moved, &head).unwrap();

        assert!(caches.has_dirty());
    }

    /// `git worktree add --detach` moves no branch, and the commits made there
    /// are on none.
    #[test]
    fn commits_only_a_detached_worktree_is_on_are_listed() {
        let repo = TempRepo::with_commits(1);
        let elsewhere = tempfile::TempDir::new().unwrap();
        let linked_path = elsewhere.path().join("linked");
        repo.repo().worktree("linked", &linked_path, None).unwrap();
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);

        let linked = Repository::open(&linked_path).unwrap();
        let base = linked.head().unwrap().peel_to_commit().unwrap();
        linked.set_head_detached(base.id()).unwrap();
        let signature = repo.signature();
        let detached = linked
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                "on no branch",
                &base.tree().unwrap(),
                &[&base],
            )
            .unwrap();

        let data = gather(&repo, &caches, 10);
        assert!(data
            .recent_commits
            .iter()
            .any(|commit| commit.oid == detached));

        // Nor does the checkout going away again.
        std::fs::remove_dir_all(&linked_path).unwrap();
        let data = gather(&repo, &caches, 10);
        assert!(!data
            .recent_commits
            .iter()
            .any(|commit| commit.oid == detached));
    }

    #[test]
    fn a_commit_is_in_history_while_a_ref_or_a_detached_head_leads_to_it() {
        let repo = TempRepo::with_commits(2);
        let git = repo.repo();
        let tip = repo.head_oid();
        let parent = git.find_commit(tip).unwrap().parent_id(0).unwrap();
        let tree = git.find_commit(tip).unwrap().tree().unwrap();
        let signature = repo.signature();
        let base = git.find_commit(tip).unwrap();
        let loose = git
            .commit(
                None,
                &signature,
                &signature,
                "on no branch",
                &tree,
                &[&base],
            )
            .unwrap();

        let in_history = |oid| commit_is_in_history(repo.path(), oid).unwrap();
        assert!(in_history(tip));
        assert!(in_history(parent));
        assert!(!in_history(loose));
        assert!(!in_history(git2::Oid::from_bytes(&[7; 20]).unwrap()));

        git.set_head_detached(loose).unwrap();
        assert!(in_history(loose));
    }

    /// A sync tool's duplicate of a ref file, or a branch whose commit is lost.
    #[test]
    fn a_ref_git_cannot_read_leaves_the_rest_readable() {
        let repo = TempRepo::with_commits(3);
        let heads = repo.repo().path().join("refs/heads");
        std::fs::write(heads.join("lost"), format!("{}\n", "1".repeat(40))).unwrap();
        std::fs::copy(
            heads.join(TempRepo::DEFAULT_BRANCH),
            heads.join(format!("{} 2", TempRepo::DEFAULT_BRANCH)),
        )
        .unwrap();

        let data = gather(&repo, &Arc::new(RefreshCaches::default()), 10);

        assert_eq!(data.recent_commits.len(), 3);
        assert!(data
            .branches
            .iter()
            .any(|branch| branch.name == TempRepo::DEFAULT_BRANCH));
    }

    #[test]
    fn a_repository_without_commits_names_its_branch() {
        let repo = TempRepo::init();
        repo.repo().set_head("refs/heads/trunk").unwrap();

        let data = gather(&repo, &Arc::new(RefreshCaches::default()), 10);

        assert_eq!(data.head_branch.as_deref(), Some("trunk"));
        assert!(!data.head_detached);
        assert_eq!(data.worktrees[0].branch.as_deref(), Some("trunk"));
        assert_eq!(data.worktrees[0].head_oid, None);
        assert!(data.recent_commits.is_empty());
    }

    #[test]
    fn branches_and_tags_are_in_number_order() {
        let repo = TempRepo::with_commits(1);
        for name in ["release/10", "release/9"] {
            repo.branch(name);
        }
        let head = repo.repo().revparse_single("HEAD").unwrap();
        for name in ["v1.9.0", "v1.10.0"] {
            repo.repo().tag_lightweight(name, &head, false).unwrap();
        }

        let data = gather(&repo, &Arc::new(RefreshCaches::default()), 10);

        let releases: Vec<_> = data
            .branches
            .iter()
            .filter(|branch| branch.name.starts_with("release/"))
            .map(|branch| branch.name.as_str())
            .collect();
        assert_eq!(releases, ["release/9", "release/10"]);
        let tags: Vec<_> = data.tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(tags, ["v1.10.0", "v1.9.0"], "the newest version first");
    }

    #[test]
    fn commits_no_remote_branch_reaches_are_unpushed() {
        let repo = TempRepo::with_commits(3);
        let head = repo.head_oid();
        let parent = repo
            .repo()
            .find_commit(head)
            .unwrap()
            .parent(0)
            .unwrap()
            .id();
        repo.repo()
            .reference("refs/remotes/origin/main", parent, true, "test")
            .unwrap();

        let data = gather(&repo, &Arc::new(RefreshCaches::default()), 10);

        assert!(data.unpushed_commits.contains(&head));
        assert!(!data.unpushed_commits.contains(&parent));
        assert_eq!(data.unpushed_commits.len(), 1);
    }

    #[test]
    fn with_no_remote_every_loaded_commit_is_unpushed() {
        let repo = TempRepo::with_commits(2);
        let data = gather(&repo, &Arc::new(RefreshCaches::default()), 10);
        assert_eq!(data.unpushed_commits.len(), data.recent_commits.len());
    }

    #[test]
    fn a_stale_result_hands_its_changes_back() {
        let repo = TempRepo::with_commits(1);
        let caches = Arc::new(RefreshCaches::default());
        gather(&repo, &caches, 10);

        caches.mark_root_dirty(repo.path());
        let data = gather(&repo, &caches, 10);
        assert!(!caches.has_dirty(), "the gather took the change on");

        caches.mark_dirty(data.covered);
        assert!(caches.has_dirty(), "and gave it back when thrown away");
    }

    #[test]
    fn an_extended_window_is_the_list_the_next_refresh_reuses() {
        let repo = TempRepo::with_commits(8);
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 3);
        let labels = CommitLabels::new(&first.branches, &first.tags);

        let (window, has_more, _) = extend_commit_window(
            &caches,
            repo.path(),
            &first.recent_commits,
            5,
            &labels,
            Some("nobody-saves-this@example.com"),
        )
        .unwrap();
        assert_eq!(window.len(), 3, "the author filter matches nothing new");
        assert!(!has_more);

        let (window, has_more, _) = extend_commit_window(
            &caches,
            repo.path(),
            &first.recent_commits,
            5,
            &labels,
            None,
        )
        .unwrap();
        assert_eq!(window.len(), 8);
        assert!(!has_more);

        let next = gather(&repo, &caches, 8);
        assert!(
            Arc::ptr_eq(&next.recent_commits, &window),
            "no `git log` ran for the paged-in window"
        );
    }

    #[test]
    fn a_new_commit_is_loaded_rather_than_reused() {
        let repo = TempRepo::with_commits(3);
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 10);

        let new_tip = repo.commit("one more");
        let second = gather(&repo, &caches, 10);

        assert!(!Arc::ptr_eq(&first.recent_commits, &second.recent_commits));
        assert_eq!(second.recent_commits[0].oid, new_tip);
    }

    #[test]
    fn a_new_tag_on_a_loaded_commit_is_labelled_rather_than_reused() {
        let repo = TempRepo::with_commits(2);
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 10);

        let tip = repo.head_oid();
        let git = repo.repo();
        git.reference("refs/tags/v1", tip, true, "test").unwrap();
        let second = gather(&repo, &caches, 10);

        assert!(!Arc::ptr_eq(&first.recent_commits, &second.recent_commits));
        assert!(second.recent_commits[0]
            .refs
            .iter()
            .any(|label| matches!(label, RefLabel::Tag(name) if name == "v1")));
    }

    #[test]
    fn a_different_limit_or_author_filter_is_not_served_from_the_last_list() {
        let repo = TempRepo::with_commits(5);
        let caches = Arc::new(RefreshCaches::default());
        let wide = gather(&repo, &caches, 10);

        let narrow = gather(&repo, &caches, 2);
        assert_eq!(narrow.recent_commits.len(), 2);
        assert!(narrow.has_more_commits);
        assert!(!Arc::ptr_eq(&wide.recent_commits, &narrow.recent_commits));

        let mut filtered = request(&repo, &caches, 2);
        filtered.author_filter = Some("nobody@example.com".to_string());
        assert!(filtered.gather().unwrap().recent_commits.is_empty());
    }

    #[test]
    fn moving_head_without_moving_a_branch_reloads_the_list() {
        let repo = TempRepo::with_commits(3);
        let caches = Arc::new(RefreshCaches::default());
        let first = gather(&repo, &caches, 10);

        // Detach onto the commit the branch already points at: no branch or
        // tag moved, but HEAD is now walked and labelled on its own.
        let git = repo.repo();
        git.set_head_detached(repo.head_oid()).unwrap();
        let second = gather(&repo, &caches, 10);

        assert!(second.head_detached);
        assert!(!Arc::ptr_eq(&first.recent_commits, &second.recent_commits));
    }

    #[test]
    fn a_refresh_without_caches_never_reuses() {
        let repo = TempRepo::with_commits(2);
        let first = gather_refresh_data(repo.path(), 10).unwrap();
        let second = gather_refresh_data(repo.path(), 10).unwrap();
        assert!(!Arc::ptr_eq(&first.recent_commits, &second.recent_commits));
    }

    /// The previous run saved the whole window; this run restores it and the
    /// first refresh shows it without running `git log`.
    #[test]
    fn a_saved_history_is_reused_by_the_first_refresh() {
        let repo = TempRepo::with_commits(6);
        let dir = tempfile::TempDir::new().unwrap();
        let previous_run = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        gather(&repo, &previous_run, 4);

        let this_run = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        let restored = this_run
            .restore_saved_history(repo.path())
            .expect("the saved window is restored");
        assert_eq!(restored.commits.len(), 4, "the whole window was saved");
        assert!(restored.has_more_commits);
        assert!(
            this_run.restore_saved_history(repo.path()).is_none(),
            "only read once"
        );

        let first = gather(&repo, &this_run, 4);
        assert!(Arc::ptr_eq(&first.recent_commits, &restored.commits));
    }

    /// A window the user paged past the limit in the last run comes back
    /// whole, and the first refresh neither cuts it back nor reloads it.
    #[test]
    fn a_restored_window_longer_than_the_limit_is_kept() {
        let repo = TempRepo::with_commits(8);
        let dir = tempfile::TempDir::new().unwrap();
        let previous_run = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        gather(&repo, &previous_run, 6);

        let this_run = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        let restored = this_run.restore_saved_history(repo.path()).unwrap();
        let mut first = request(&repo, &this_run, 3);
        first.first_batch = Some(2);
        let data = first.gather().unwrap();

        assert_eq!(data.recent_commits.len(), 6);
        assert!(Arc::ptr_eq(&data.recent_commits, &restored.commits));
    }

    /// `git fetch --unshallow` rewrites `shallow` and moves no ref. The saved
    /// list's parents are wrong after it, so it must not be shown.
    #[test]
    fn a_saved_history_is_not_restored_after_the_shallow_file_changes() {
        let repo = TempRepo::with_commits(3);
        let dir = tempfile::TempDir::new().unwrap();
        let previous_run = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        gather(&repo, &previous_run, 10);

        let first = repo.repo().head().unwrap().target().unwrap();
        std::fs::write(
            repo.repo().commondir().join("shallow"),
            format!("{first}\n"),
        )
        .unwrap();

        let this_run = RefreshCaches::saving_history_in(dir.path().to_path_buf());
        assert!(this_run.restore_saved_history(repo.path()).is_none());
    }

    /// A short first batch is not what the next run should restore; only the
    /// full window is saved.
    #[test]
    fn a_first_batch_is_not_saved() {
        let repo = TempRepo::with_commits(6);
        let dir = tempfile::TempDir::new().unwrap();
        let caches = Arc::new(RefreshCaches::saving_history_in(dir.path().to_path_buf()));
        let mut first = request(&repo, &caches, 6);
        first.first_batch = Some(2);
        assert_eq!(first.gather().unwrap().recent_commits.len(), 2);

        let next_run = RefreshCaches::saving_history_in(dir.path().to_path_buf());
        assert!(next_run.restore_saved_history(repo.path()).is_none());
    }
}

#[cfg(test)]
mod sparse_checkout_tests {
    use crate::sparse::test_support::sparse_repo;

    #[test]
    fn a_sparse_checkout_shows_no_deleted_files() {
        let repo = sparse_repo();
        let status = super::compute_working_tree_status(repo.path(), None, true).unwrap();
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert!(status.staged.is_empty(), "{:?}", status.staged);

        std::fs::remove_file(repo.path().join("keep/a.txt")).unwrap();
        let status = super::compute_working_tree_status(repo.path(), None, true).unwrap();
        let unstaged: Vec<_> = status
            .unstaged
            .iter()
            .map(|file| file.path.clone())
            .collect();
        assert_eq!(unstaged, vec![std::path::PathBuf::from("keep/a.txt")]);
    }

    /// Checking a file out leaves it and the index with the same timestamp,
    /// so libgit2 compares contents and sees the filtered file as changed.
    #[test]
    fn a_filtered_file_git_finds_unchanged_is_not_listed() {
        let repo = crate::filters::test_support::filtered_repo();
        repo.write_file("a.up", "hello\n");
        crate::filters::stage(repo.repo(), &["a.up"]).unwrap();
        std::fs::File::options()
            .write(true)
            .open(repo.path().join("a.up"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();

        let status = super::compute_working_tree_status(repo.path(), None, true).unwrap();
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert_eq!(status.staged.len(), 1);

        repo.write_file("a.up", "edited\n");
        let status = super::compute_working_tree_status(repo.path(), None, true).unwrap();
        assert_eq!(status.unstaged.len(), 1);
    }
}

#[cfg(test)]
mod apply_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// The filter was switched on while an operation's refresh was reading.
    #[test]
    fn a_list_read_under_another_filter_does_not_replace_the_one_on_screen() {
        let repo = TempRepo::with_commits(3);
        let mut project = GitProject::empty_at(repo.path().to_path_buf());
        project.apply_refresh_data(gather_refresh_data(repo.path(), 50).unwrap());
        assert_eq!(project.recent_commits.len(), 3);

        let unfiltered = gather_refresh_data(repo.path(), 50).unwrap();
        project.set_commit_author_filter(Some("nobody@example.com".to_string()));
        project.recent_commits = Arc::new(Vec::new());
        project.apply_refresh_data(unfiltered);

        assert!(project.recent_commits.is_empty());
        assert!(
            project.refresh_caches.has_dirty(),
            "the list for the filter is still to be read against these refs"
        );
    }

    /// More history was paged in while a refresh was reading a shorter window.
    #[test]
    fn a_shorter_window_does_not_take_loaded_history_away() {
        let repo = TempRepo::with_commits(5);
        let mut project = GitProject::empty_at(repo.path().to_path_buf());
        let whole = gather_refresh_data(repo.path(), 50).unwrap();
        let mut short = gather_refresh_data(repo.path(), 50).unwrap();
        // The smallest limit is larger than this history.
        short.recent_commits = Arc::new(short.recent_commits[..2].to_vec());
        short.has_more_commits = true;

        project.apply_refresh_data(whole);
        project.apply_refresh_data(short);

        assert_eq!(project.recent_commits.len(), 5);
    }
}
