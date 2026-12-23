use gpui::{AsyncApp, Context};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::refresh::{linked_checkout_exists, lock, Dirty, RefreshCaches, RefreshRequest};
use super::{GitProject, GitProjectEvent, RefreshData};

/// How often the watcher looks at what the filesystem events have marked.
/// The loop runs on a background thread and touches the UI thread only to
/// apply a refresh, so an idle tick costs a few atomic loads.
const TICK: Duration = Duration::from_millis(300);

/// How long a burst of events (a checkout rewriting many files, a build) is
/// left to settle before the refresh it triggers starts.
const DEBOUNCE: Duration = Duration::from_millis(200);

/// The least time between the end of one watcher refresh and the start of the
/// next. See [`gather_floor`].
const MIN_GATHER_GAP: Duration = Duration::from_millis(300);

/// How long the watcher will go without fingerprinting the git directories
/// when nothing under them appears to have changed, for the tab in front.
///
/// The scan is normally driven by the filesystem watcher, which is immediate.
/// This is the safety net for the cases where notify cannot be trusted —
/// network shares, some container mounts — where the cost of being slow to
/// notice is a stale sidebar and the cost of polling hard is a permanent
/// fraction of a core per open tab.
const FINGERPRINT_FALLBACK: Duration = Duration::from_secs(5);

/// The same safety net for a tab in the background, which nobody is looking
/// at and which refreshes when it is brought forward anyway.
const INACTIVE_FINGERPRINT_FALLBACK: Duration = Duration::from_secs(30);

/// How often the status of a linked worktree that is not watched is read
/// again although its index and HEAD have not moved — the only way an edit
/// in a checkout nobody watches is ever noticed.
const UNWATCHED_STATUS_INTERVAL: Duration = Duration::from_secs(60);

/// How often a checkout whose status could not be read is tried again.
const UNREAD_STATUS_INTERVAL: Duration = Duration::from_secs(5);

/// How many refreshes in a row have to fail before the user is told. One can
/// fail for a ref that is locked at that moment.
const FAILURES_TO_REPORT: u32 = 3;

/// Bound on the directories each checkout remembers the ignore answer for.
const IGNORE_MEMO_LIMIT: usize = 4096;

/// How long to wait after a refresh before the watcher may start another.
///
/// At least [`MIN_GATHER_GAP`], and half as long again as the last refresh
/// took: a repository whose refresh takes ten seconds is refreshed at most
/// every twenty-five, rather than back to back for as long as an agent keeps
/// writing to it.
pub(super) fn gather_floor(last_gather: Duration) -> Duration {
    MIN_GATHER_GAP.max(last_gather.mul_f64(1.5))
}

/// How long to leave a repository alone after `failures` refreshes in a row
/// failed: two seconds, doubling to at most a minute.
fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1 << failures.min(6)).min(Duration::from_secs(60))
}

/// Fold a file's length and mtime into `hasher`. Returns whether the file's
/// metadata was readable (i.e. the file exists).
fn mix_file_meta(hasher: &mut DefaultHasher, path: &Path) -> bool {
    match path.metadata() {
        Ok(meta) => {
            meta.len().hash(hasher);
            if let Ok(mtime) = meta.modified() {
                mtime.hash(hasher);
            }
            true
        }
        Err(_) => false,
    }
}

/// Files whose presence in a checkout's git directory is a merge, rebase,
/// cherry-pick or revert in progress.
const IN_PROGRESS_FILES: [&str; 6] = [
    "MERGE_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// Fingerprint the refs every checkout shares, from the common git directory.
///
/// `packed-refs` is hashed by *content* as well as size and mtime, so two
/// distinct states whose mtimes collapse to the same coarse timestamp (FAT32
/// ~2s, some network/WSL/SMB mounts) are still told apart. Loose ref files are
/// covered by metadata plus their directory mtimes instead — see
/// [`scan_refs`]. The stash reflog and the config are included because the
/// stash list and the remotes are read from them, and the worktree registry
/// because adding, removing or locking a worktree need not move a ref.
///
/// `None` when the directory holds none of it, which is not a repository.
fn refs_fingerprint(common_dir: &Path) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    let packed = common_dir.join("packed-refs");
    let mut any = mix_file_meta(&mut hasher, &packed);
    if let Ok(content) = std::fs::read(&packed) {
        content.hash(&mut hasher);
    }
    any |= mix_file_meta(&mut hasher, &common_dir.join("config"));
    any |= mix_file_meta(&mut hasher, &common_dir.join("logs/refs/stash"));

    // Each file's hash is XOR-accumulated so the order `read_dir` happens to
    // return doesn't perturb the result; the accumulator is mixed in once.
    let mut refs_acc: u64 = 0;
    for subdir in ["refs/heads", "refs/remotes", "refs/tags", "refs/stash"] {
        let path = common_dir.join(subdir);
        if path.is_file() {
            mix_file_meta(&mut hasher, &path);
        } else {
            scan_refs(&path, &mut refs_acc);
        }
    }
    if let Ok(worktrees) = std::fs::read_dir(common_dir.join("worktrees")) {
        for dir in worktrees.flatten().map(|entry| entry.path()) {
            let mut entry_hasher = DefaultHasher::new();
            dir.hash(&mut entry_hasher);
            linked_checkout_exists(&dir).hash(&mut entry_hasher);
            dir.join("locked").exists().hash(&mut entry_hasher);
            refs_acc ^= entry_hasher.finish();
        }
    }
    refs_acc.hash(&mut hasher);

    any.then(|| hasher.finish())
}

/// Fingerprint one checkout's own state from its git directory: its HEAD and
/// the branch it points at (by content, for the same coarse-timestamp reason
/// as [`refs_fingerprint`]), its index (by size and mtime; it can be large)
/// and any operation in progress.
///
/// Branch refs live in the common directory, not in a linked worktree's own.
pub(super) fn checkout_fingerprint(git_dir: &Path, common_dir: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    let head = git_dir.join("HEAD");
    mix_file_meta(&mut hasher, &head);
    let head_content = std::fs::read_to_string(&head).ok();
    head_content.hash(&mut hasher);
    if let Some(reference) = head_content
        .as_deref()
        .and_then(|content| content.strip_prefix("ref: "))
    {
        let reference = reference.trim();
        for dir in [git_dir, common_dir] {
            let path = dir.join(reference);
            mix_file_meta(&mut hasher, &path);
            std::fs::read(&path).ok().hash(&mut hasher);
        }
    }
    mix_file_meta(&mut hasher, &git_dir.join("index"));
    for name in IN_PROGRESS_FILES {
        git_dir.join(name).exists().hash(&mut hasher);
    }
    // Written on every mark, which need not move HEAD.
    mix_file_meta(&mut hasher, &git_dir.join("BISECT_LOG"));
    hasher.finish()
}

/// The git directories' state, as a refresh needs to know it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct GitStateFingerprints {
    /// The refs every checkout shares. See [`refs_fingerprint`].
    pub refs: Option<u64>,
    /// Each checkout's HEAD, index and operation state, by working directory.
    pub checkouts: HashMap<PathBuf, u64>,
}

impl GitStateFingerprints {
    /// What moved between `self` and `current`. A moved ref needs a refresh;
    /// a moved checkout needs its status walked again. A checkout seen for the
    /// first time is not reported: it has no cached status, so the refresh
    /// that the change to the worktree list brings walks it anyway.
    pub fn changes_to(&self, current: &Self) -> Dirty {
        let mut dirty = Dirty {
            repository: self.refs != current.refs
                || self
                    .checkouts
                    .keys()
                    .any(|root| !current.checkouts.contains_key(root)),
            ..Dirty::default()
        };
        for (root, fingerprint) in &current.checkouts {
            if self
                .checkouts
                .get(root)
                .is_some_and(|previous| previous != fingerprint)
            {
                dirty.roots.insert(root.clone());
            }
        }
        dirty
    }
}

/// Fingerprint the shared refs under `common_dir` and each of `checkouts`,
/// given as `(working directory, git directory)`.
pub(super) fn scan_git_state(
    common_dir: &Path,
    checkouts: &[(PathBuf, PathBuf)],
) -> GitStateFingerprints {
    GitStateFingerprints {
        refs: refs_fingerprint(common_dir),
        checkouts: checkouts
            .iter()
            .map(|(root, git_dir)| (root.clone(), checkout_fingerprint(git_dir, common_dir)))
            .collect(),
    }
}

/// Recursively accumulate an order-independent fingerprint over every ref file
/// under `dir` (its path, size and mtime) plus the mtime of each directory
/// visited. `read_dir` yields entries in a filesystem-dependent order, so each
/// entry's hash is XOR-folded into `acc` — that keeps the result stable across
/// scans of an unchanged directory while still changing when any ref file is
/// added, removed or modified.
///
/// Ref files are deliberately *not* read. This runs every poll tick for the main
/// repo and each watched worktree, so on a repo with thousands of refs opening
/// every one of them was a sustained I/O load that scaled with refs × tabs.
/// Directory mtimes stand in for content: git updates a ref by writing a lock
/// file and renaming it into place, which touches the containing directory even
/// when the ref file's own size (a fixed-width OID) and mtime do not move. The
/// ref that matters most for HEAD state — the checked-out branch — is still
/// content-hashed separately by [`git_state_fingerprint`], as are `HEAD` and
/// `packed-refs`.
fn scan_refs(dir: &Path, acc: &mut u64) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    if let Ok(meta) = std::fs::metadata(dir) {
        if let Ok(mtime) = meta.modified() {
            let mut dir_hasher = DefaultHasher::new();
            dir.hash(&mut dir_hasher);
            mtime.hash(&mut dir_hasher);
            *acc ^= dir_hasher.finish();
        }
    }

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_refs(&path, acc);
        } else if let Ok(meta) = entry.metadata() {
            let mut file_hasher = DefaultHasher::new();
            path.hash(&mut file_hasher);
            meta.len().hash(&mut file_hasher);
            if let Ok(mtime) = meta.modified() {
                mtime.hash(&mut file_hasher);
            }
            *acc ^= file_hasher.finish();
        }
    }
}

/// Resolve the per-worktree git dir for a linked worktree under the main repo.
/// A worktree's `.git` is a file containing `gitdir: <path>` pointing into
/// `<main>/.git/worktrees/<name>/`. We read that redirect here so fingerprinting
/// still works when the caller only has the worktree's working-tree path.
fn worktree_git_dir(worktree_path: &Path) -> Option<PathBuf> {
    let dot_git = worktree_path.join(".git");
    let content = std::fs::read_to_string(&dot_git).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("gitdir:") {
            let p = PathBuf::from(rest.trim());
            return Some(if p.is_absolute() {
                p
            } else {
                worktree_path.join(p)
            });
        }
    }
    None
}

/// The git directory of the checkout at `worktree_path`: where its `.git` file
/// points for a linked worktree, its `.git` directory otherwise.
pub(super) fn checkout_git_dir(worktree_path: &Path) -> PathBuf {
    worktree_git_dir(worktree_path).unwrap_or_else(|| worktree_path.join(".git"))
}

fn repository_git_dirs(repo_path: &Path) -> Option<(PathBuf, PathBuf)> {
    let repo = git2::Repository::open(repo_path).ok()?;
    Some((repo.path().to_path_buf(), repo.commondir().to_path_buf()))
}

/// Gitignore filtering for the notify callback, one handle per watched checkout.
///
/// `Repository::status_should_ignore` resolves the path it is given against the
/// workdir of the repository it is asked. Asking the main repository about a
/// path inside a *linked worktree* therefore evaluates a nonsense relative path
/// and answers "not ignored" no matter what that worktree's `.gitignore` says —
/// so a `cargo build` in a watched worktree woke a refresh for every file the
/// compiler wrote. Routing each event path to the checkout that owns it, and
/// asking about the path *relative to that root*, makes the answer correct.
struct IgnoreRepos {
    repos: Vec<IgnoreRoot>,
}

/// One watched checkout's gitignore handle, and the directories it has already
/// answered for.
///
/// Each `status_should_ignore` call has libgit2 build the ignore rules for the
/// path's directory from scratch, and a build writes thousands of files under
/// `target/` or `node_modules/` in a burst. Remembering which directories are
/// ignored answers every later event beneath one from a map.
struct IgnoreRoot {
    root: PathBuf,
    repo: git2::Repository,
    /// Workdir-relative directory → whether it is ignored.
    dirs: HashMap<PathBuf, bool>,
}

impl IgnoreRoot {
    fn is_ignored(&mut self, relative: &Path) -> bool {
        // The directories above the path, outermost first.
        let mut parents: Vec<&Path> = relative
            .ancestors()
            .skip(1)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect();
        parents.reverse();
        if parents.iter().any(|dir| self.dirs.get(*dir) == Some(&true)) {
            return true;
        }
        // A workdir-relative path sidesteps libgit2's absolute-path
        // relativization entirely, which is where the cross-worktree answer
        // went wrong.
        if !self.repo.status_should_ignore(relative).unwrap_or(false) {
            return false;
        }
        // Ignored: find the outermost directory above it that is, so the next
        // event beneath that directory is answered without libgit2.
        if self.dirs.len() > IGNORE_MEMO_LIMIT {
            self.dirs.clear();
        }
        for dir in parents {
            let repo = &self.repo;
            let ignored = *self
                .dirs
                .entry(dir.to_path_buf())
                .or_insert_with(|| repo.status_should_ignore(dir).unwrap_or(false));
            if ignored {
                break;
            }
        }
        true
    }
}

impl IgnoreRepos {
    fn new() -> Self {
        Self { repos: Vec::new() }
    }

    /// Open a handle for `root` if one is not held already.
    fn add(&mut self, root: &Path) {
        if self.repos.iter().any(|entry| entry.root == root) {
            return;
        }
        match git2::Repository::open(root) {
            Ok(repo) => self.repos.push(IgnoreRoot {
                root: root.to_path_buf(),
                repo,
                dirs: HashMap::new(),
            }),
            Err(e) => log::debug!("No gitignore filtering for {}: {}", root.display(), e),
        }
    }

    /// Drop handles for roots that are no longer watched.
    fn retain_roots(&mut self, keep: &HashSet<PathBuf>) {
        self.repos.retain(|entry| keep.contains(&entry.root));
    }

    /// Forget every remembered answer, because an ignore file changed.
    fn forget_answers(&mut self) {
        for entry in &mut self.repos {
            entry.dirs.clear();
        }
    }

    /// The watched checkout that owns `path`. See [`owning_root`].
    fn owner(&self, path: &Path) -> Option<&Path> {
        owning_root(self.repos.iter().map(|entry| entry.root.as_path()), path)
    }

    /// Whether `path` is ignored by the checkout that owns it. A path under no
    /// watched root counts as not ignored, so unknown changes still wake a
    /// refresh rather than being silently dropped.
    fn is_ignored(&mut self, path: &Path) -> bool {
        let Some(owner) = self.owner(path).map(Path::to_path_buf) else {
            return false;
        };
        let Some(entry) = self.repos.iter_mut().find(|entry| entry.root == owner) else {
            return false;
        };
        match path.strip_prefix(&entry.root) {
            Ok(relative) if relative.as_os_str().is_empty() => false,
            Ok(relative) => entry.is_ignored(relative),
            Err(_) => false,
        }
    }
}

/// The checkout that owns `path`: the deepest watched root containing it.
///
/// A linked worktree may live inside the main checkout, and when it does the
/// main repository almost certainly ignores that directory — you do not want a
/// worktree showing up as untracked files in its own parent. Asking every root
/// and taking any "yes" would let that answer suppress events for files the
/// worktree itself tracks, leaving its status and diff stale while the user
/// edits them. Only the innermost checkout has standing to answer.
fn owning_root<'a>(roots: impl Iterator<Item = &'a Path>, path: &Path) -> Option<&'a Path> {
    roots
        .filter(|root| {
            path.strip_prefix(root)
                .is_ok_and(|relative| !relative.as_os_str().is_empty())
        })
        .max_by_key(|root| root.components().count())
}

/// What the watcher needs to know about its project, kept current by the
/// project on the UI thread and read by the watcher loop on a background
/// thread, so that the loop never has to wake the UI thread to ask.
pub(super) struct WatchState {
    /// Whether the project's tab is the one in front. A project in the
    /// background notes what changed and refreshes when it comes forward.
    active: AtomicBool,
    /// The project's refresh generation. A watcher refresh gathered under an
    /// older one is thrown away when it arrives.
    generation: AtomicU64,
    config: Mutex<WatchConfig>,
    /// Bumped whenever `config` changes, so the loop re-reads it only then.
    config_version: AtomicU64,
}

/// The parts of a project's state the watcher acts on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct WatchConfig {
    /// How many commits a refresh loads.
    pub limit: usize,
    /// "My Commits": only this author's commits.
    pub author_filter: Option<String>,
    /// Every linked worktree's working directory, the project's own excluded.
    pub linked_roots: Vec<PathBuf>,
    /// The linked worktree the user is inspecting, if any.
    pub inspected: Option<PathBuf>,
    /// The `watch_all_worktrees` setting.
    pub watch_all: bool,
}

impl WatchState {
    pub fn new(config: WatchConfig) -> Self {
        Self {
            active: AtomicBool::new(true),
            generation: AtomicU64::new(0),
            config: Mutex::new(config),
            config_version: AtomicU64::new(0),
        }
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Relaxed);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }

    pub fn set_config(&self, config: WatchConfig) {
        let mut current = lock(&self.config);
        if *current != config {
            *current = config;
            self.config_version.fetch_add(1, Ordering::Release);
        }
    }

    /// The config, if it changed since `seen`, which is updated.
    pub(super) fn config_since(&self, seen: &mut Option<u64>) -> Option<WatchConfig> {
        let version = self.config_version.load(Ordering::Acquire);
        if *seen == Some(version) {
            return None;
        }
        *seen = Some(version);
        Some(lock(&self.config).clone())
    }
}

/// The linked worktrees the watcher watches: all of them with
/// `watch_all_worktrees` on, and always the one being inspected — its file
/// list and diff are on screen, so they have to stay live.
pub(super) fn watched_roots(config: &WatchConfig, repo_path: &Path) -> HashSet<PathBuf> {
    let mut roots: HashSet<PathBuf> = if config.watch_all {
        config.linked_roots.iter().cloned().collect()
    } else {
        HashSet::new()
    };
    if let Some(inspected) = &config.inspected {
        if inspected != repo_path {
            roots.insert(inspected.clone());
        }
    }
    roots
}

/// Whether any component of `path` is a `.git` directory or file.
fn is_git_path(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == ".git")
}

/// Whether a change to `path` could change what is ignored.
fn is_ignore_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".gitignore") || path.ends_with("info/exclude")
}

/// What the watcher loop has for the UI thread.
enum WatcherMessage {
    Refresh(Box<WatcherRefresh>),
    /// Refreshes keep failing, and what is on screen is getting old.
    RefreshFailed(anyhow::Error),
    /// Changes will be missed. Sent once.
    WatchFailed(notify::Error),
}

/// A refresh the watcher gathered, on its way to the UI thread.
struct WatcherRefresh {
    data: RefreshData,
    /// The project's refresh generation when the gather started.
    generation: u64,
}

/// The watcher loop's own state. Lives on a background thread for as long as
/// the project does.
struct WatchLoop {
    repo_path: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    caches: Arc<RefreshCaches>,
    state: Weak<WatchState>,
    /// Kept alive here; dropping it stops the notifications.
    watcher: Option<RecommendedWatcher>,
    ignore: Arc<Mutex<IgnoreRepos>>,
    /// Set by the notify callback when something under a git directory
    /// changed, which is the only time the fingerprint scan can tell anything
    /// new.
    git_dirty: Arc<AtomicBool>,
    config_version: Option<u64>,
    /// Linked worktrees being watched.
    watched: HashSet<PathBuf>,
    /// Linked worktrees not being watched, whose status is read again on an
    /// interval.
    unwatched: Vec<PathBuf>,
    last_scan: Instant,
    last_unwatched_refresh: Instant,
    last_unread_retry: Instant,
    next_gather: Instant,
    /// How many refreshes in a row have failed.
    failures: u32,
    /// Why the filesystem is not, or not fully, watched, until reported.
    watch_error: Option<notify::Error>,
    watch_error_reported: bool,
}

impl WatchLoop {
    /// Open the repository and start the filesystem watcher. Runs on a
    /// background thread: watching a large tree recursively walks it.
    fn start(repo_path: PathBuf, caches: Arc<RefreshCaches>, state: Weak<WatchState>) -> Self {
        let (git_dir, common_dir) = repository_git_dirs(&repo_path).unwrap_or_else(|| {
            let fallback = repo_path.join(".git");
            (fallback.clone(), fallback)
        });

        // One gitignore handle per watched checkout, kept in step with the
        // watched set by `sync_watched`.
        let ignore = Arc::new(Mutex::new(IgnoreRepos::new()));
        lock(&ignore).add(&repo_path);
        let git_dirty = Arc::new(AtomicBool::new(false));

        let watcher = {
            let ignore = ignore.clone();
            let git_dirty = git_dirty.clone();
            let caches = caches.clone();
            let main_root = repo_path.clone();
            notify::recommended_watcher(move |result: Result<notify::Event, notify::Error>| {
                match result {
                    Ok(event) => route_event(&event, &main_root, &ignore, &git_dirty, &caches),
                    // Whatever this was about went unseen.
                    Err(e) => {
                        log::warn!("Filesystem watcher error: {}", e);
                        rescan_watched(&main_root, &ignore, &git_dirty, &caches);
                    }
                }
            })
        };
        let mut watch_error = None;
        let watcher = match watcher {
            Ok(mut watcher) => {
                if let Err(e) = watcher.watch(&repo_path, RecursiveMode::Recursive) {
                    log::warn!(
                        "Failed to watch repository directory for filesystem changes: {}",
                        e
                    );
                    watch_error = Some(e);
                }
                // A linked worktree or a `.git` file pointing elsewhere puts
                // the git directory outside the tree just watched, and without
                // this the fingerprint scan would only ever run on the slow
                // fallback for those repositories.
                for dir in [&git_dir, &common_dir] {
                    if dir.starts_with(&repo_path) {
                        continue;
                    }
                    if let Err(e) = watcher.watch(dir, RecursiveMode::Recursive) {
                        log::warn!("Failed to watch git directory {}: {}", dir.display(), e);
                        watch_error.get_or_insert(e);
                    }
                }
                Some(watcher)
            }
            Err(e) => {
                log::warn!("Failed to create filesystem watcher: {}", e);
                watch_error = Some(e);
                None
            }
        };

        // A baseline for the first scan to compare with. A refresh that got
        // here first has already recorded one, and this one is as good.
        let checkouts = caches.checkouts_or(&repo_path, &git_dir);
        caches.observe_git_state(scan_git_state(&common_dir, &checkouts));

        let now = Instant::now();
        Self {
            repo_path,
            git_dir,
            common_dir,
            caches,
            state,
            watcher,
            ignore,
            git_dirty,
            config_version: None,
            watched: HashSet::new(),
            unwatched: Vec::new(),
            last_scan: now,
            last_unwatched_refresh: now,
            last_unread_retry: now,
            next_gather: now,
            failures: 0,
            watch_error,
            watch_error_reported: false,
        }
    }

    async fn run(mut self, messages: smol::channel::Sender<WatcherMessage>) {
        loop {
            smol::Timer::after(TICK).await;
            // The project is gone: stop, which drops the notify watcher.
            let Some(state) = self.state.upgrade() else {
                break;
            };
            let active = state.is_active();
            let watched_changed = match state.config_since(&mut self.config_version) {
                Some(config) => self.sync_watched(&config),
                None => false,
            };
            drop(state);
            if let Some(error) = self.watch_error.take() {
                if !std::mem::replace(&mut self.watch_error_reported, true)
                    && messages
                        .send(WatcherMessage::WatchFailed(error))
                        .await
                        .is_err()
                {
                    break;
                }
            }

            // Fingerprint the git directories only when the watcher saw one
            // change, the watched set changed, or the fallback is due. The
            // scan reads sentinel files and `metadata()`s every loose ref,
            // which measured 6.4ms p95 against a 200-ref repository, so it
            // does not run every tick.
            let fallback = if active {
                FINGERPRINT_FALLBACK
            } else {
                INACTIVE_FINGERPRINT_FALLBACK
            };
            if self.git_dirty.swap(false, Ordering::Relaxed)
                || watched_changed
                || self.last_scan.elapsed() >= fallback
            {
                self.last_scan = Instant::now();
                let checkouts = self.caches.checkouts_or(&self.repo_path, &self.git_dir);
                let moved = self
                    .caches
                    .observe_git_state(scan_git_state(&self.common_dir, &checkouts));
                if !moved.is_empty() {
                    log::debug!("watcher: git state changed, scheduling refresh");
                    self.caches.mark_dirty(moved);
                }
            }

            // A tab in the background keeps what it has noted and refreshes
            // once it is brought forward.
            if !active {
                continue;
            }

            if !self.unwatched.is_empty()
                && self.last_unwatched_refresh.elapsed() >= UNWATCHED_STATUS_INTERVAL
            {
                self.last_unwatched_refresh = Instant::now();
                for root in &self.unwatched {
                    self.caches.mark_root_dirty(root);
                }
            }

            if self.last_unread_retry.elapsed() >= UNREAD_STATUS_INTERVAL {
                self.last_unread_retry = Instant::now();
                self.caches.retry_unread();
            }

            if !self.caches.has_dirty() || Instant::now() < self.next_gather {
                continue;
            }

            // Let a burst of events (a checkout touching many files) settle
            // into one refresh. Anything arriving during the wait or the
            // gather is marked dirty again and picked up by a later tick.
            smol::Timer::after(DEBOUNCE).await;
            let Some(state) = self.state.upgrade() else {
                break;
            };
            let generation = state.generation.load(Ordering::Acquire);
            let config = lock(&state.config).clone();
            drop(state);

            let request = RefreshRequest {
                repo_path: self.repo_path.clone(),
                limit: config.limit,
                first_batch: None,
                author_filter: config.author_filter,
                caches: self.caches.clone(),
                rescan_all: false,
                roots: Vec::new(),
            };
            let started = Instant::now();
            let gathered = request.gather();
            self.next_gather = Instant::now() + gather_floor(started.elapsed());
            let message = match gathered {
                Ok(data) => {
                    log::debug!("watcher: refresh gathered in {:?}", started.elapsed());
                    self.failures = 0;
                    WatcherMessage::Refresh(Box::new(WatcherRefresh { data, generation }))
                }
                // What it had taken on is marked dirty again, so the next try
                // reads it.
                Err(e) => {
                    self.failures += 1;
                    self.next_gather = self
                        .next_gather
                        .max(Instant::now() + retry_delay(self.failures));
                    log::warn!("watcher: refresh failed: {:#}", e);
                    if self.failures != FAILURES_TO_REPORT {
                        continue;
                    }
                    WatcherMessage::RefreshFailed(e)
                }
            };
            if messages.send(message).await.is_err() {
                break;
            }
        }
    }

    /// Bring the watched set in line with `config`, returning whether it
    /// changed — which changes what the fingerprint scan covers, so the next
    /// scan must run even if nothing on disk moved.
    fn sync_watched(&mut self, config: &WatchConfig) -> bool {
        let desired = watched_roots(config, &self.repo_path);
        self.unwatched = config
            .linked_roots
            .iter()
            .filter(|root| !desired.contains(*root))
            .cloned()
            .collect();
        if desired == self.watched {
            return false;
        }

        if let Some(watcher) = self.watcher.as_mut() {
            for removed in self.watched.difference(&desired) {
                if let Err(e) = watcher.unwatch(removed) {
                    log::debug!("Failed to unwatch {}: {}", removed.display(), e);
                }
            }
            for added in desired.difference(&self.watched) {
                if let Err(e) = watcher.watch(added, RecursiveMode::Recursive) {
                    log::warn!("Failed to watch worktree {}: {}", added.display(), e);
                    // One that is gone has nothing to watch.
                    if added.exists() {
                        self.watch_error.get_or_insert(e);
                    }
                }
            }
        }
        {
            let mut ignore = lock(&self.ignore);
            let mut keep = desired.clone();
            keep.insert(self.repo_path.clone());
            ignore.retain_roots(&keep);
            for root in &desired {
                ignore.add(root);
            }
        }
        // Events for a worktree that was not watched were never seen, so the
        // first refresh after it is watched reads it fresh.
        for added in desired.difference(&self.watched) {
            self.caches.mark_root_dirty(added);
        }
        self.watched = desired;
        true
    }
}

/// Note what a filesystem event changed, for the next refresh.
///
/// A change under a git directory is not a working-tree change, but it is
/// exactly what the fingerprint scan exists to detect — a commit, a checkout,
/// a branch move — so it only flags the scan. Any other change marks the
/// checkout that owns the path dirty, unless that checkout ignores the path
/// (`target/`, `node_modules/`). Tracked files, even modified ones, are never
/// reported as ignored, so real changes still pass through.
fn route_event(
    event: &notify::Event,
    main_root: &Path,
    ignore: &Mutex<IgnoreRepos>,
    git_dirty: &AtomicBool,
    caches: &RefreshCaches,
) {
    // Events were dropped: a queue overflowed, or the platform coalesced a
    // burst. There is no telling what they were about.
    if event.need_rescan() {
        rescan_watched(main_root, ignore, git_dirty, caches);
        return;
    }
    let changes_files = matches!(
        event.kind,
        notify::EventKind::Create(_) | notify::EventKind::Modify(_) | notify::EventKind::Remove(_)
    );
    let mut ignore = lock(ignore);
    for path in &event.paths {
        if is_ignore_file(path) {
            ignore.forget_answers();
        }
        if is_git_path(path) {
            git_dirty.store(true, Ordering::Relaxed);
            continue;
        }
        if !changes_files || ignore.is_ignored(path) {
            continue;
        }
        let root = ignore.owner(path).unwrap_or(main_root).to_path_buf();
        caches.mark_root_dirty(&root);
    }
}

/// Have the next refresh read every watched checkout and look at the git
/// directories, because changes went unseen.
fn rescan_watched(
    main_root: &Path,
    ignore: &Mutex<IgnoreRepos>,
    git_dirty: &AtomicBool,
    caches: &RefreshCaches,
) {
    git_dirty.store(true, Ordering::Relaxed);
    let mut ignore = lock(ignore);
    ignore.forget_answers();
    caches.mark_root_dirty(main_root);
    for entry in &ignore.repos {
        caches.mark_root_dirty(&entry.root);
    }
}

impl GitProject {
    /// Start watching the repository for filesystem changes.
    ///
    /// Always watches the project's own checkout. With the
    /// `watch_all_worktrees` setting on, also watches every linked worktree;
    /// the one being inspected is watched regardless. Every other linked
    /// worktree is noticed through its index and HEAD, and read again on an
    /// interval. Toggling the setting or adding and removing worktrees takes
    /// effect without restarting the app.
    ///
    /// Everything but applying a finished refresh happens on a background
    /// thread: starting the watcher, the fingerprint scans and the gathers.
    pub(super) fn start_watcher(&mut self, cx: &mut Context<Self>) {
        self.settings_observer = Some(cx.observe_global::<rgitui_settings::SettingsState>(
            |this, cx| {
                let watch_all = cx
                    .try_global::<rgitui_settings::SettingsState>()
                    .is_some_and(|settings| settings.settings().watch_all_worktrees);
                if this.watch_all_worktrees != watch_all {
                    this.watch_all_worktrees = watch_all;
                    this.sync_watch_state();
                }
            },
        ));
        self.watch_all_worktrees = cx
            .try_global::<rgitui_settings::SettingsState>()
            .is_some_and(|settings| settings.settings().watch_all_worktrees);
        self.sync_watch_state();

        let (sender, receiver) = smol::channel::bounded::<WatcherMessage>(1);
        let repo_path = self.repo_path.clone();
        let caches = self.refresh_caches.clone();
        let state = Arc::downgrade(&self.watch);
        cx.background_executor()
            .spawn(async move {
                WatchLoop::start(repo_path, caches, state).run(sender).await;
            })
            .detach();

        cx.spawn(async move |this, cx: &mut AsyncApp| {
            while let Ok(message) = receiver.recv().await {
                let handled = cx.update(|cx| {
                    this.update(cx, |this, cx| match message {
                        WatcherMessage::Refresh(refresh) => {
                            this.apply_watcher_refresh(*refresh, cx)
                        }
                        WatcherMessage::RefreshFailed(e) => this.refresh_failed(&e, cx),
                        WatcherMessage::WatchFailed(e) => cx.emit(GitProjectEvent::WatchFailed(
                            super::error_message(&anyhow::Error::new(e)),
                        )),
                    })
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Apply a refresh the watcher gathered, unless a newer refresh landed
    /// while it was being gathered.
    fn apply_watcher_refresh(&mut self, refresh: WatcherRefresh, cx: &mut Context<Self>) {
        // An operation or full refresh that applied meanwhile has newer state.
        // What this one took on goes back to be read again, since the newer
        // refresh may not have read it.
        if self.refresh_generation() != refresh.generation {
            log::debug!(
                "watcher: dropping stale refresh (gen {} != {})",
                refresh.generation,
                self.refresh_generation()
            );
            self.refresh_caches.mark_dirty(refresh.data.covered);
            return;
        }

        // Ahead/behind survives this apply through
        // `carry_forward_branch_graph_state`, which keys on the branch tip and
        // the upstream tip.
        self.apply_refresh_data(refresh.data);

        // A reference point may have moved — HEAD most often, via a checkout
        // in a terminal — which drops the flags derived from it. Nothing else
        // on this path recomputes them.
        if self.needs_graph_state_refresh() {
            self.refresh_ahead_behind(cx);
        }

        cx.emit(GitProjectEvent::StatusChanged);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nested_worktree_answers_for_its_own_files() {
        let main = Path::new("/repo");
        let nested = Path::new("/repo/feature");
        let roots = [main, nested];

        // The main checkout very likely ignores `feature/` — a worktree inside
        // it would otherwise read as a pile of untracked files — so letting it
        // answer would suppress events for files the worktree tracks.
        assert_eq!(
            owning_root(roots.into_iter(), Path::new("/repo/feature/src/main.rs")),
            Some(nested)
        );
        assert_eq!(
            owning_root(roots.into_iter(), Path::new("/repo/src/main.rs")),
            Some(main)
        );
    }

    #[test]
    fn a_path_under_no_watched_root_has_no_owner() {
        let roots = [Path::new("/repo")];
        assert_eq!(
            owning_root(roots.into_iter(), Path::new("/elsewhere/file.rs")),
            None
        );
    }

    #[test]
    fn a_root_does_not_own_itself() {
        // Stripping the prefix leaves nothing, and asking libgit2 whether a
        // checkout ignores its own directory is not a question with an answer.
        let roots = [Path::new("/repo")];
        assert_eq!(owning_root(roots.into_iter(), Path::new("/repo")), None);
    }

    #[test]
    fn the_checked_out_branch_is_fingerprinted_by_content() {
        let temp = tempfile::TempDir::new().unwrap();
        let git_dir = temp.path();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let reference = git_dir.join("refs/heads/main");
        std::fs::write(&reference, format!("{}\n", "1".repeat(40))).unwrap();
        let before = checkout_fingerprint(git_dir, git_dir);
        std::fs::write(&reference, format!("{}\n", "2".repeat(40))).unwrap();
        let after = checkout_fingerprint(git_dir, git_dir);
        assert_ne!(before, after);
    }

    #[test]
    fn the_floor_is_half_again_the_last_gather_and_never_under_the_minimum() {
        assert_eq!(gather_floor(Duration::ZERO), MIN_GATHER_GAP);
        assert_eq!(gather_floor(Duration::from_millis(100)), MIN_GATHER_GAP);
        assert_eq!(gather_floor(Duration::from_millis(200)), MIN_GATHER_GAP);
        assert_eq!(
            gather_floor(Duration::from_millis(400)),
            Duration::from_millis(600)
        );
        assert_eq!(
            gather_floor(Duration::from_secs(26)),
            Duration::from_secs(39)
        );
    }

    fn fingerprints(refs: u64, checkouts: &[(&str, u64)]) -> GitStateFingerprints {
        GitStateFingerprints {
            refs: Some(refs),
            checkouts: checkouts
                .iter()
                .map(|(root, fingerprint)| (PathBuf::from(root), *fingerprint))
                .collect(),
        }
    }

    #[test]
    fn a_moved_checkout_is_dirty_and_the_others_are_not() {
        let before = fingerprints(1, &[("/main", 1), ("/linked", 1)]);
        let after = fingerprints(1, &[("/main", 1), ("/linked", 2)]);
        let dirty = before.changes_to(&after);
        assert_eq!(dirty.roots, HashSet::from([PathBuf::from("/linked")]));
        assert!(!dirty.repository);
    }

    #[test]
    fn a_moved_ref_needs_a_refresh_but_no_walk() {
        let dirty = fingerprints(1, &[("/main", 1)]).changes_to(&fingerprints(2, &[("/main", 1)]));
        assert!(dirty.repository);
        assert!(dirty.roots.is_empty());
    }

    #[test]
    fn a_new_checkout_is_left_to_the_list_change_and_a_gone_one_is_noticed() {
        let added = fingerprints(1, &[("/main", 1)])
            .changes_to(&fingerprints(1, &[("/main", 1), ("/linked", 1)]));
        assert!(added.is_empty());

        let removed = fingerprints(1, &[("/main", 1), ("/linked", 1)])
            .changes_to(&fingerprints(1, &[("/main", 1)]));
        assert!(removed.repository);
    }

    #[test]
    fn the_inspected_worktree_is_watched_with_the_setting_off() {
        let config = WatchConfig {
            linked_roots: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            inspected: Some(PathBuf::from("/b")),
            ..WatchConfig::default()
        };
        assert_eq!(
            watched_roots(&config, Path::new("/repo")),
            HashSet::from([PathBuf::from("/b")])
        );

        let all = WatchConfig {
            watch_all: true,
            ..config
        };
        assert_eq!(watched_roots(&all, Path::new("/repo")).len(), 2);
    }

    #[test]
    fn the_watch_config_is_reread_only_after_it_changes() {
        let state = WatchState::new(WatchConfig::default());
        let mut seen = None;
        assert!(state.config_since(&mut seen).is_some(), "first look");
        assert!(state.config_since(&mut seen).is_none());

        state.set_config(WatchConfig::default());
        assert!(state.config_since(&mut seen).is_none(), "nothing changed");

        state.set_config(WatchConfig {
            limit: 2_000,
            ..WatchConfig::default()
        });
        assert_eq!(state.config_since(&mut seen).map(|c| c.limit), Some(2_000));
    }

    /// Ref files outside the checked-out branch are tracked by metadata and
    /// directory mtime rather than by reading each one, so adding or removing a
    /// ref must still move the fingerprint.
    #[test]
    fn fingerprint_tracks_added_and_removed_refs() {
        let temp = tempfile::TempDir::new().unwrap();
        let git_dir = temp.path();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/remotes/origin")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git_dir.join("refs/heads/main"),
            format!("{}\n", "1".repeat(40)),
        )
        .unwrap();
        std::fs::write(git_dir.join("config"), "").unwrap();

        let baseline = refs_fingerprint(git_dir).unwrap();

        let remote_ref = git_dir.join("refs/remotes/origin/feature");
        std::fs::write(&remote_ref, format!("{}\n", "3".repeat(40))).unwrap();
        let with_ref = refs_fingerprint(git_dir).unwrap();
        assert_ne!(baseline, with_ref, "adding a remote ref must be visible");

        std::fs::remove_file(&remote_ref).unwrap();
        let without_ref = refs_fingerprint(git_dir).unwrap();
        assert_ne!(with_ref, without_ref, "removing a ref must be visible");
        // Not expected to equal `baseline`: the directory mtime moved when the
        // ref was created and again when it was removed, and that mtime is part
        // of the fingerprint. Fingerprints only need to differ when state
        // differs, never to be reproducible across a round trip.
    }

    #[test]
    fn a_repository_that_keeps_failing_is_left_alone_for_longer() {
        assert_eq!(retry_delay(1), Duration::from_secs(2));
        assert_eq!(retry_delay(3), Duration::from_secs(8));
        assert_eq!(retry_delay(40), Duration::from_secs(60));
    }

    /// The accumulator must not depend on `read_dir` ordering.
    #[test]
    fn fingerprint_is_stable_across_repeated_scans() {
        let temp = tempfile::TempDir::new().unwrap();
        let git_dir = temp.path();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git_dir.join("refs/heads/main"),
            format!("{}\n", "1".repeat(40)),
        )
        .unwrap();
        std::fs::write(git_dir.join("config"), "").unwrap();
        for i in 0..25 {
            std::fs::write(
                git_dir.join(format!("refs/tags/v{i}")),
                format!("{}\n", "a".repeat(40)),
            )
            .unwrap();
        }

        let first = refs_fingerprint(git_dir).unwrap();
        let second = refs_fingerprint(git_dir).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn linked_worktree_uses_redirected_and_common_git_dirs() {
        let temp = tempfile::TempDir::new().unwrap();
        let main_path = temp.path().join("main");
        let linked_path = temp.path().join("linked");
        let repo = git2::Repository::init(&main_path).unwrap();
        let sig = git2::Signature::now("Test", "test@example.com").unwrap();
        let tree_oid = repo.index().unwrap().write_tree().unwrap();
        let tree = repo.find_tree(tree_oid).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[])
            .unwrap();
        drop(tree);
        repo.worktree("linked", &linked_path, None).unwrap();

        let (git_dir, common_dir) = repository_git_dirs(&linked_path).unwrap();
        assert_ne!(git_dir, linked_path.join(".git"));
        assert_eq!(common_dir, repo.commondir());
        assert_eq!(
            same_file::Handle::from_path(checkout_git_dir(&linked_path)).ok(),
            same_file::Handle::from_path(&git_dir).ok()
        );
        assert!(refs_fingerprint(&common_dir).is_some());

        // Committing in the linked worktree moves its fingerprint and leaves
        // the main checkout's alone.
        let checkouts = vec![
            (main_path.clone(), repo.path().to_path_buf()),
            (linked_path.clone(), git_dir.clone()),
        ];
        let before = scan_git_state(&common_dir, &checkouts);
        let linked = git2::Repository::open(&linked_path).unwrap();
        let head = linked.head().unwrap().peel_to_commit().unwrap();
        let tree = head.tree().unwrap();
        linked
            .commit(Some("HEAD"), &sig, &sig, "in linked", &tree, &[&head])
            .unwrap();
        let after = scan_git_state(&common_dir, &checkouts);
        let dirty = before.changes_to(&after);
        assert!(dirty.roots.contains(&linked_path));
        assert!(!dirty.roots.contains(&main_path));
    }
}

#[cfg(test)]
mod ignore_repos_tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    /// Main repo with a committed `/target` ignore rule plus a linked worktree
    /// that inherits it. The worktree lives *outside* the main working
    /// directory, which is where linked worktrees normally sit and where the
    /// cross-checkout ignore question actually bites.
    fn repo_with_worktree() -> (TempRepo, tempfile::TempDir) {
        let fixture = TempRepo::init();
        fixture.commit_file(".gitignore", "/target\n", "add gitignore");

        let elsewhere = tempfile::TempDir::new().unwrap();
        let worktree_path = elsewhere.path().join("feature");
        {
            let repo = fixture.repo();
            let head = repo.head().unwrap().peel_to_commit().unwrap();
            repo.branch("feature", &head, false).unwrap();
            let reference = repo.find_reference("refs/heads/feature").unwrap();
            let mut opts = git2::WorktreeAddOptions::new();
            opts.reference(Some(&reference));
            repo.worktree("feature", &worktree_path, Some(&opts))
                .unwrap();
        }

        (fixture, elsewhere)
    }

    /// The checkout [`repo_with_worktree`] added, inside its temp directory.
    fn worktree_path(elsewhere: &tempfile::TempDir) -> PathBuf {
        elsewhere.path().join("feature")
    }

    /// Adding a detached worktree, or deleting a worktree's folder, moves no
    /// ref.
    #[test]
    fn fingerprint_tracks_the_worktrees() {
        let (repo, elsewhere) = repo_with_worktree();
        let git_dir = repo.repo().path().to_path_buf();
        let baseline = refs_fingerprint(&git_dir).unwrap();

        std::fs::remove_dir_all(worktree_path(&elsewhere)).unwrap();
        assert_ne!(baseline, refs_fingerprint(&git_dir).unwrap());
    }

    #[test]
    fn ignored_build_output_in_the_main_repo_is_filtered() {
        let fixture = TempRepo::init();
        fixture.commit_file(".gitignore", "/target\n", "add gitignore");
        let mut repos = IgnoreRepos::new();
        repos.add(fixture.path());

        assert!(repos.is_ignored(&fixture.path().join("target/debug/app.exe")));
        assert!(!repos.is_ignored(&fixture.path().join("src/main.rs")));
    }

    /// The first event under an ignored directory finds the directory; every
    /// later one is answered from the map.
    #[test]
    fn an_ignored_directory_is_remembered() {
        let fixture = TempRepo::init();
        fixture.commit_file(".gitignore", "/target\n", "add gitignore");
        fixture.write_file("target/debug/app.exe", "binary");
        let mut repos = IgnoreRepos::new();
        repos.add(fixture.path());

        assert!(repos.is_ignored(&fixture.path().join("target/debug/app.exe")));
        assert_eq!(
            repos.repos[0].dirs.get(Path::new("target")),
            Some(&true),
            "the outermost ignored directory is the one remembered"
        );
        assert!(!repos.repos[0].dirs.contains_key(Path::new("target/debug")));
        assert!(repos.is_ignored(&fixture.path().join("target/release/other.o")));

        repos.forget_answers();
        assert!(repos.repos[0].dirs.is_empty());
    }

    #[test]
    fn a_file_ignored_by_pattern_leaves_its_directory_unignored() {
        let fixture = TempRepo::init();
        fixture.commit_file(".gitignore", "*.o\n", "add gitignore");
        fixture.write_file("src/lib.o", "object");
        let mut repos = IgnoreRepos::new();
        repos.add(fixture.path());

        assert!(repos.is_ignored(&fixture.path().join("src/lib.o")));
        assert_eq!(repos.repos[0].dirs.get(Path::new("src")), Some(&false));
        assert!(!repos.is_ignored(&fixture.path().join("src/lib.rs")));
    }

    #[test]
    fn an_event_marks_the_checkout_that_owns_it() {
        let (fixture, elsewhere) = repo_with_worktree();
        let worktree_path = worktree_path(&elsewhere);
        let ignore = Mutex::new(IgnoreRepos::new());
        lock(&ignore).add(fixture.path());
        lock(&ignore).add(&worktree_path);
        let git_dirty = AtomicBool::new(false);
        let caches = RefreshCaches::default();

        let event = |path: PathBuf| {
            notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
                .add_path(path)
        };
        route_event(
            &event(worktree_path.join("src/main.rs")),
            fixture.path(),
            &ignore,
            &git_dirty,
            &caches,
        );
        route_event(
            &event(worktree_path.join("target/debug/app.exe")),
            fixture.path(),
            &ignore,
            &git_dirty,
            &caches,
        );
        assert_eq!(
            caches.take_dirty().roots,
            HashSet::from([worktree_path.clone()]),
            "the worktree's own edit, and not its ignored build output"
        );
        assert!(!git_dirty.load(Ordering::Relaxed));

        route_event(
            &event(fixture.path().join(".git/refs/heads/main")),
            fixture.path(),
            &ignore,
            &git_dirty,
            &caches,
        );
        assert!(git_dirty.load(Ordering::Relaxed));
    }

    /// The main repository cannot answer for a path inside a *different*
    /// checkout: libgit2 resolves the path against its own workdir, so the
    /// answer comes back "not ignored" and every file a compiler writes in the
    /// worktree used to wake a refresh.
    #[test]
    fn a_worktree_needs_its_own_handle_to_filter_its_build_output() {
        let (fixture, elsewhere) = repo_with_worktree();
        let worktree_path = worktree_path(&elsewhere);
        let build_output = worktree_path.join("target/debug/app.exe");

        let mut main_only = IgnoreRepos::new();
        main_only.add(fixture.path());
        assert!(
            !main_only.is_ignored(&build_output),
            "the main repo has no basis to answer for another checkout"
        );

        let mut both = IgnoreRepos::new();
        both.add(fixture.path());
        both.add(&worktree_path);
        assert!(both.is_ignored(&build_output));
        assert!(!both.is_ignored(&worktree_path.join("src/main.rs")));
    }

    #[test]
    fn a_mixed_event_marks_the_checkout_for_its_tracked_path() {
        let fixture = TempRepo::init();
        fixture.commit_file(".gitignore", "/target\n", "add gitignore");
        let ignore = Mutex::new(IgnoreRepos::new());
        lock(&ignore).add(fixture.path());
        let caches = RefreshCaches::default();

        let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(fixture.path().join("target/debug/app.exe"))
            .add_path(fixture.path().join("src/main.rs"));
        route_event(
            &event,
            fixture.path(),
            &ignore,
            &AtomicBool::new(false),
            &caches,
        );
        assert!(caches.has_dirty());
    }

    #[test]
    fn dropping_a_root_stops_it_answering() {
        let (fixture, elsewhere) = repo_with_worktree();
        let worktree_path = worktree_path(&elsewhere);
        let build_output = worktree_path.join("target/debug/app.exe");
        let mut repos = IgnoreRepos::new();
        repos.add(fixture.path());
        repos.add(&worktree_path);
        assert!(repos.is_ignored(&build_output));

        let keep: HashSet<PathBuf> = std::iter::once(fixture.path().to_path_buf()).collect();
        repos.retain_roots(&keep);
        assert!(!repos.is_ignored(&build_output));
    }
}
