//! A quick look at a repository that is not open: what the home screen shows
//! beside each recent repository.
//!
//! Everything here touches the disk and runs on a background thread.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use git2::{BranchType, Repository, RepositoryInitOptions, StatusOptions};
use rgitui_i18n::msg;

use crate::project::messages::error;

/// What a repository looks like from the outside, without opening it as a
/// project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoGlance {
    /// The checked-out branch, or `None` while HEAD is detached. It has no
    /// commits yet when `last_commit_time` is `None`.
    pub branch: Option<String>,
    /// Files with uncommitted changes, staged or not, untracked included.
    pub changed_files: usize,
    /// Commits the branch has that its upstream does not.
    pub ahead: usize,
    /// Commits the upstream has that the branch does not.
    pub behind: usize,
    /// The first line of HEAD's commit message.
    pub last_commit_subject: Option<String>,
    /// When HEAD's commit was made, in seconds since the Unix epoch.
    pub last_commit_time: Option<i64>,
    /// Linked worktrees, not counting the main one.
    pub worktree_count: usize,
}

/// Reads the facts the home screen shows for the repository at `path`.
///
/// Untracked directories count once rather than being walked, which keeps a
/// repository with a large ignored-but-untracked tree quick to look at.
pub fn repo_glance(path: &Path) -> Result<RepoGlance> {
    let repo = Repository::open(path)
        .with_context(|| format!("{} is not a Git repository", path.display()))?;

    let head = repo.head().ok();
    let branch = crate::project::checked_out_branch(&repo);
    let head_commit = head.as_ref().and_then(|head| head.peel_to_commit().ok());

    let (ahead, behind) = match (&branch, &head_commit) {
        (Some(name), Some(commit)) => upstream_divergence(&repo, name, commit.id()),
        _ => (0, 0),
    };

    let changed_files = if repo.is_bare() {
        0
    } else {
        let mut options = StatusOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(false)
            .exclude_submodules(true);
        repo.statuses(Some(&mut options))
            .map(|statuses| crate::sparse::StatusFilter::new(&repo, &statuses).count(&statuses))
            .unwrap_or(0)
    };

    let worktree_count = repo
        .worktrees()
        .map(|names| names.iter().flatten().count())
        .unwrap_or(0);

    Ok(RepoGlance {
        branch,
        changed_files,
        ahead,
        behind,
        last_commit_subject: head_commit
            .as_ref()
            .and_then(|commit| commit.summary().ok().flatten().map(str::to_owned)),
        last_commit_time: head_commit.as_ref().map(|commit| commit.time().seconds()),
        worktree_count,
    })
}

/// How far `branch` at `tip` has drifted from its upstream, or nothing when it
/// tracks none.
fn upstream_divergence(repo: &Repository, branch: &str, tip: git2::Oid) -> (usize, usize) {
    let Ok(local) = repo.find_branch(branch, BranchType::Local) else {
        return (0, 0);
    };
    let Some(upstream_tip) = local.upstream().ok().and_then(|up| up.get().target()) else {
        return (0, 0);
    };
    repo.graph_ahead_behind(tip, upstream_tip).unwrap_or((0, 0))
}

/// Creates an empty repository in `path`, making the directory if needed, and
/// returns its working directory.
///
/// Refuses a directory that is already the top of a repository, where `git
/// init` would quietly reinitialise it.
pub fn init_repository(path: &Path) -> Result<PathBuf> {
    if path.join(".git").exists() {
        return Err(error(msg!("git.init.exists", path = path.display())));
    }
    std::fs::create_dir_all(path).map_err(|cause| {
        error(msg!(
            "git.init.folder_failed",
            path = path.display(),
            error = cause.to_string()
        ))
    })?;
    let mut options = RepositoryInitOptions::new();
    options.mkdir(false);
    let repo = Repository::init_opts(path, &options).map_err(|cause| {
        error(msg!(
            "git.init.failed",
            path = path.display(),
            error = cause.message()
        ))
    })?;
    Ok(repo
        .workdir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    #[test]
    fn a_clean_repository_reports_its_branch_and_last_commit() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one", "First line\n\nBody text");
        let glance = repo_glance(repo.path()).expect("a repository");
        assert_eq!(glance.branch.as_deref(), Some(TempRepo::DEFAULT_BRANCH));
        assert_eq!(glance.last_commit_subject.as_deref(), Some("First line"));
        assert!(glance.last_commit_time.is_some());
        assert_eq!(glance.changed_files, 0);
        assert_eq!((glance.ahead, glance.behind), (0, 0));
        assert_eq!(glance.worktree_count, 0);
    }

    #[test]
    fn a_clean_sparse_checkout_has_no_changed_files() {
        let repo = crate::sparse::test_support::sparse_repo();
        let glance = repo_glance(repo.path()).expect("a repository");
        assert_eq!(glance.changed_files, 0);
    }

    #[test]
    fn changed_and_untracked_files_are_counted_once_each() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one", "init");
        repo.write_file("a.txt", "two");
        repo.write_file("new/one.txt", "x");
        repo.write_file("new/two.txt", "y");
        repo.write_file("b.txt", "z");
        repo.stage("b.txt");
        let glance = repo_glance(repo.path()).expect("a repository");
        // a.txt modified, b.txt added, and the untracked `new/` directory.
        assert_eq!(glance.changed_files, 3);
    }

    #[test]
    fn an_unborn_branch_has_no_commit() {
        let repo = TempRepo::init();
        let glance = repo_glance(repo.path()).expect("a repository");
        assert_eq!(glance.branch.as_deref(), Some(TempRepo::DEFAULT_BRANCH));
        assert!(glance.last_commit_subject.is_none());
        assert!(glance.last_commit_time.is_none());
    }

    #[test]
    fn a_detached_head_has_no_branch() {
        let repo = TempRepo::init();
        let oid = repo.commit_file("a.txt", "one", "init");
        repo.repo().set_head_detached(oid).expect("detach");
        let glance = repo_glance(repo.path()).expect("a repository");
        assert!(glance.branch.is_none());
        assert_eq!(glance.last_commit_subject.as_deref(), Some("init"));
    }

    #[test]
    fn divergence_from_the_upstream_is_counted() {
        let repo = TempRepo::init();
        let base = repo.commit_file("a.txt", "one", "base");
        let upstream = repo.commit_file("a.txt", "two", "upstream only");
        repo.repo()
            .reference("refs/remotes/origin/main", upstream, true, "test")
            .expect("remote ref");
        repo.repo()
            .reset(
                &repo.repo().find_object(base, None).expect("base"),
                git2::ResetType::Hard,
                None,
            )
            .expect("reset");
        repo.commit_file("b.txt", "x", "local one");
        repo.commit_file("c.txt", "y", "local two");
        let mut config = repo.repo().config().expect("config");
        config
            .set_str("branch.main.remote", "origin")
            .expect("remote");
        config
            .set_str("branch.main.merge", "refs/heads/main")
            .expect("merge");
        repo.repo()
            .remote("origin", "https://example.invalid/repo.git")
            .expect("remote");

        let glance = repo_glance(repo.path()).expect("a repository");
        assert_eq!((glance.ahead, glance.behind), (2, 1));
    }

    #[test]
    fn a_folder_that_is_not_a_repository_is_an_error() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        assert!(repo_glance(dir.path()).is_err());
    }

    #[test]
    fn init_creates_a_repository_in_a_new_folder() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let target = dir.path().join("fresh");
        let workdir = init_repository(&target).expect("created");
        assert!(target.join(".git").is_dir());
        assert!(repo_glance(&workdir).is_ok());
    }

    #[test]
    fn init_refuses_an_existing_repository() {
        let repo = TempRepo::init();
        assert!(init_repository(repo.path()).is_err());
    }
}
