//! Reviewing a line of work against the branch it will merge into: everything
//! a worktree or branch changed since it left its base, as one diff.
//!
//! The diff runs from `merge-base(base, head)` to `head`, so commits that
//! landed on the base since are not shown as reversed. A worktree's review can
//! go on to its working tree, staged and unstaged changes and new files
//! included, which is what an agent has written but not yet committed.

use std::path::Path;

use anyhow::{Context as _, Result};
use git2::{DiffOptions, Repository};
use rgitui_settings::DiffContentOptions;

use super::diff::{apply_content_options, detect_renames, parse_multi_file_diff};
use crate::types::{BranchInfo, CommitDiff};

/// The branch work is reviewed against: `main`, else `master`, local before
/// remote-tracking — the same one the merged flags are measured against.
pub fn trunk_branch(branches: &[BranchInfo]) -> Option<&BranchInfo> {
    [
        ("main", false),
        ("master", false),
        ("origin/main", true),
        ("origin/master", true),
    ]
    .into_iter()
    .find_map(|(wanted, remote)| {
        branches.iter().find(|branch| {
            branch.is_remote == remote && branch.name == wanted && branch.tip_oid.is_some()
        })
    })
}

/// What a review compares, to say so above its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewSummary {
    /// The ref the work is compared against, as given.
    pub base: String,
    /// The fork point the diff starts from.
    pub merge_base: git2::Oid,
    /// The commit the work is at.
    pub head: git2::Oid,
    /// Commits on the work's side since the fork point.
    pub commits: usize,
    /// Whether the diff shows more than `head` holds: it ran on to the
    /// working tree, and the working tree differs from `head`. Then no pair
    /// of commits describes it.
    pub includes_uncommitted: bool,
}

/// A review: its files, as the detail panel shows a commit's, and what they
/// compare.
#[derive(Debug, Clone)]
pub struct ReviewDiff {
    pub diff: CommitDiff,
    pub summary: ReviewSummary,
}

/// The changes `head` made since it forked from `base`, in the checkout or
/// repository at `repo_path`: `merge-base(base, head)..head`. With
/// `include_uncommitted`, the diff runs on to the checkout's working tree, so
/// `head` should be `HEAD`.
///
/// `base` and `head` are anything `git rev-parse` takes: branch names, tags,
/// commit ids. Disk and history work: call it off the UI thread.
pub fn compute_review_diff(
    repo_path: &Path,
    base: &str,
    head: &str,
    include_uncommitted: bool,
    options: DiffContentOptions,
) -> Result<ReviewDiff> {
    let repo = Repository::open(repo_path)
        .with_context(|| format!("Could not open the repository at {}", repo_path.display()))?;
    let resolve = |spec: &str| -> Result<git2::Oid> {
        Ok(repo
            .revparse_single(spec)
            .with_context(|| format!("'{spec}' does not name a commit in this repository"))?
            .peel_to_commit()
            .with_context(|| format!("'{spec}' does not name a commit in this repository"))?
            .id())
    };
    let base_oid = resolve(base)?;
    let head_oid = resolve(head)?;
    let merge_base = repo.merge_base(base_oid, head_oid).with_context(|| {
        format!("'{head}' and '{base}' share no history, so there is nothing to compare")
    })?;

    let mut walk = repo.revwalk()?;
    walk.push(head_oid)?;
    walk.hide(merge_base)?;
    let commits = walk.count();

    let base_tree = repo.find_commit(merge_base)?.tree()?;
    let head_tree = repo.find_commit(head_oid)?.tree()?;
    let includes_uncommitted = include_uncommitted && working_tree_differs(&repo, &head_tree)?;
    let diff = if includes_uncommitted {
        tree_to_working_tree(&repo, &base_tree, options)?
    } else {
        tree_to_tree(&repo, &base_tree, &head_tree, options)?
    };
    Ok(ReviewDiff {
        diff,
        summary: ReviewSummary {
            base: base.to_string(),
            merge_base,
            head: head_oid,
            commits,
            includes_uncommitted,
        },
    })
}

/// The difference between two revisions, `from` → `to`, in the repository at
/// `repo_path`: a review of committed work, read again from the two commits
/// it compared.
pub fn compute_compare_diff(
    repo_path: &Path,
    from: &str,
    to: &str,
    options: DiffContentOptions,
) -> Result<CommitDiff> {
    let repo = Repository::open(repo_path)
        .with_context(|| format!("Could not open the repository at {}", repo_path.display()))?;
    let from_tree = revision_tree(&repo, from)?;
    let to_tree = revision_tree(&repo, to)?;
    tree_to_tree(&repo, &from_tree, &to_tree, options)
}

/// What the checkout at `checkout` holds that `base` does not, its staged,
/// unstaged and untracked files included: a review of a worktree with
/// uncommitted work, read again from the commit it started at.
pub fn compute_checkout_diff(
    checkout: &Path,
    base: &str,
    options: DiffContentOptions,
) -> Result<CommitDiff> {
    let repo = Repository::open(checkout)
        .with_context(|| format!("Could not open the checkout at {}", checkout.display()))?;
    let base_tree = revision_tree(&repo, base)?;
    tree_to_working_tree(&repo, &base_tree, options)
}

fn revision_tree<'repo>(repo: &'repo Repository, spec: &str) -> Result<git2::Tree<'repo>> {
    repo.revparse_single(spec)
        .and_then(|object| object.peel_to_tree())
        .with_context(|| format!("'{spec}' does not name a commit in this repository"))
}

fn tree_to_tree(
    repo: &Repository,
    from: &git2::Tree<'_>,
    to: &git2::Tree<'_>,
    options: DiffContentOptions,
) -> Result<CommitDiff> {
    let mut diff_opts = DiffOptions::new();
    apply_content_options(&mut diff_opts, options);
    let mut diff = repo.diff_tree_to_tree(Some(from), Some(to), Some(&mut diff_opts))?;
    detect_renames(&mut diff)?;
    parse_multi_file_diff(&diff)
}

fn tree_to_working_tree(
    repo: &Repository,
    from: &git2::Tree<'_>,
    options: DiffContentOptions,
) -> Result<CommitDiff> {
    let mut diff_opts = DiffOptions::new();
    apply_content_options(&mut diff_opts, options);
    diff_opts
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true);
    let mut diff = repo.diff_tree_to_workdir_with_index(Some(from), Some(&mut diff_opts))?;
    detect_renames(&mut diff)?;
    parse_multi_file_diff(&diff)
}

/// Whether the working tree holds anything `head` does not: a staged or
/// unstaged change, or a file git does not track yet.
fn working_tree_differs(repo: &Repository, head: &git2::Tree<'_>) -> Result<bool> {
    let mut diff_opts = DiffOptions::new();
    diff_opts
        .include_untracked(true)
        .recurse_untracked_dirs(true);
    let diff = repo.diff_tree_to_workdir_with_index(Some(head), Some(&mut diff_opts))?;
    Ok(diff.deltas().len() > 0)
}

/// How far each worktree has drifted from the trunk, as
/// `(worktree path, head, ahead, behind)`: commits its HEAD has that the trunk
/// does not, and the other way round.
///
/// Answers are remembered by `(head, trunk tip)` beside the branches'
/// ahead/behind, so only a worktree whose HEAD or the trunk moved costs a
/// `git rev-list --left-right --count`.
pub(super) fn divergence_from_trunk(
    repo_path: &Path,
    worktrees: &[(std::path::PathBuf, git2::Oid)],
    trunk: git2::Oid,
    caches: &super::refresh::RefreshCaches,
) -> Vec<(std::path::PathBuf, git2::Oid, usize, usize)> {
    worktrees
        .iter()
        .filter_map(|(path, head)| {
            let remembered = caches
                .graph_answers()
                .ahead_behind
                .get(&(*head, trunk))
                .copied();
            let (ahead, behind) = match remembered {
                Some(answer) => answer,
                None => {
                    let output = super::git_command()
                        .current_dir(repo_path)
                        .args([
                            "rev-list",
                            "--left-right",
                            "--count",
                            &format!("{head}...{trunk}"),
                        ])
                        .output()
                        .ok()
                        .filter(|output| output.status.success())?;
                    let answer = parse_left_right_count(&String::from_utf8_lossy(&output.stdout))?;
                    let mut answers = caches.graph_answers();
                    answers.bound();
                    answers.ahead_behind.insert((*head, trunk), answer);
                    answer
                }
            };
            Some((path.clone(), *head, ahead, behind))
        })
        .collect()
}

/// `(left, right)` from `git rev-list --left-right --count` output: two counts
/// separated by whitespace.
fn parse_left_right_count(stdout: &str) -> Option<(usize, usize)> {
    let mut counts = stdout.split_whitespace().map(str::parse::<usize>);
    let left = counts.next()?.ok()?;
    let right = counts.next()?.ok()?;
    Some((left, right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn git(dir: &Path, args: &[&str]) {
        let output = super::super::git_command()
            .current_dir(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A repository on `main` with a linked worktree `agent` that committed
    /// twice after forking, while `main` moved on by one commit.
    fn forked() -> (TempRepo, std::path::PathBuf) {
        let fixture = TempRepo::with_commits(1);
        git(fixture.path(), &["branch", "-M", "main"]);
        let worktree = fixture.path().join("linked").join("agent");
        git(
            fixture.path(),
            &[
                "worktree",
                "add",
                "-b",
                "agent",
                &worktree.display().to_string(),
            ],
        );
        for (file, message) in [("one.txt", "first"), ("two.txt", "second")] {
            std::fs::write(worktree.join(file), message).unwrap();
            git(&worktree, &["add", file]);
            git(&worktree, &["commit", "-m", message]);
        }
        std::fs::write(fixture.path().join("trunk.txt"), "trunk").unwrap();
        git(fixture.path(), &["add", "trunk.txt"]);
        git(fixture.path(), &["commit", "-m", "trunk moved"]);
        (fixture, worktree)
    }

    fn paths(review: &ReviewDiff) -> Vec<String> {
        let mut paths: Vec<String> = review
            .diff
            .files
            .iter()
            .map(|file| file.path.display().to_string())
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn left_right_counts_are_read_in_order() {
        assert_eq!(
            parse_left_right_count(
                "2	5
"
            ),
            Some((2, 5))
        );
        assert_eq!(parse_left_right_count("garbage"), None);
        assert_eq!(parse_left_right_count(""), None);
    }

    #[test]
    fn a_worktree_s_drift_from_the_trunk_is_counted_and_remembered() {
        let (fixture, worktree) = forked();
        let repo = Repository::open(fixture.path()).unwrap();
        let head = Repository::open(&worktree)
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap();
        let trunk = repo.refname_to_id("refs/heads/main").unwrap();
        let caches = super::super::refresh::RefreshCaches::default();

        let drift =
            divergence_from_trunk(fixture.path(), &[(worktree.clone(), head)], trunk, &caches);
        assert_eq!(drift, vec![(worktree.clone(), head, 2, 1)]);
        assert_eq!(
            caches.graph_answers().ahead_behind.get(&(head, trunk)),
            Some(&(2, 1))
        );
    }

    #[test]
    fn a_worktree_is_compared_from_where_it_forked_not_the_trunk_tip() {
        let (_fixture, worktree) = forked();
        let review = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            false,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(paths(&review), vec!["one.txt", "two.txt"]);
        assert_eq!(review.summary.commits, 2);
        assert!(!review.summary.includes_uncommitted);
    }

    #[test]
    fn uncommitted_and_new_files_are_included_when_asked() {
        let (_fixture, worktree) = forked();
        std::fs::write(worktree.join("one.txt"), "first, edited").unwrap();
        std::fs::write(worktree.join("draft.txt"), "untracked").unwrap();

        let without = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            false,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(paths(&without), vec!["one.txt", "two.txt"]);

        let with = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            true,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(paths(&with), vec!["draft.txt", "one.txt", "two.txt"]);
        assert!(with.summary.includes_uncommitted);
    }

    /// With nothing uncommitted the review is of the commits alone, and says
    /// so: two commits describe it exactly, which is what lets its hunks be
    /// applied and reverted.
    #[test]
    fn a_clean_worktree_s_review_holds_only_its_commits() {
        let (_fixture, worktree) = forked();
        let review = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            true,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(paths(&review), vec!["one.txt", "two.txt"]);
        assert!(!review.summary.includes_uncommitted);

        // A staged change alone is uncommitted work too.
        std::fs::write(worktree.join("staged.txt"), "staged").unwrap();
        let repo = Repository::open(&worktree).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("staged.txt")).unwrap();
        index.write().unwrap();
        let review = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            true,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert!(review.summary.includes_uncommitted);
        assert_eq!(paths(&review), vec!["one.txt", "staged.txt", "two.txt"]);
    }

    /// A review is read again from what its source names, and matches what it
    /// showed when it opened.
    #[test]
    fn a_review_read_again_from_its_ends_is_the_same_review() {
        let (fixture, worktree) = forked();
        let committed = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            true,
            DiffContentOptions::default(),
        )
        .unwrap();
        let again = compute_compare_diff(
            fixture.path(),
            &committed.summary.merge_base.to_string(),
            &committed.summary.head.to_string(),
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(again.files, committed.diff.files);

        std::fs::write(worktree.join("one.txt"), "first, edited").unwrap();
        std::fs::write(worktree.join("draft.txt"), "untracked").unwrap();
        let uncommitted = compute_review_diff(
            &worktree,
            "main",
            "HEAD",
            true,
            DiffContentOptions::default(),
        )
        .unwrap();
        let again = compute_checkout_diff(
            &worktree,
            &uncommitted.summary.merge_base.to_string(),
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(again.files, uncommitted.diff.files);

        let error =
            compute_checkout_diff(&worktree, "no-such-commit", Default::default()).unwrap_err();
        assert!(error.to_string().contains("no-such-commit"), "{error}");
    }

    #[test]
    fn two_branch_names_compare_from_the_main_checkout() {
        let (fixture, _worktree) = forked();
        let review = compute_review_diff(
            fixture.path(),
            "main",
            "agent",
            false,
            DiffContentOptions::default(),
        )
        .unwrap();
        assert_eq!(paths(&review), vec!["one.txt", "two.txt"]);
    }

    #[test]
    fn an_unknown_ref_is_named_in_the_error() {
        let (fixture, _worktree) = forked();
        let error = compute_review_diff(
            fixture.path(),
            "no-such-branch",
            "HEAD",
            false,
            DiffContentOptions::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("no-such-branch"), "{error}");
    }

    #[test]
    fn the_trunk_is_local_main_then_master_then_their_remote_copies() {
        let branch = |name: &str, remote: bool| BranchInfo {
            name: name.into(),
            is_head: false,
            is_remote: remote,
            upstream: None,
            ahead: None,
            behind: None,
            tip_oid: Some(git2::Oid::ZERO_SHA1),
            author_email: None,
            last_commit_time: None,
            is_merged_into_main: None,
            is_merged_into_head: None,
        };
        let branches = vec![branch("origin/main", true), branch("master", false)];
        assert_eq!(trunk_branch(&branches).unwrap().name, "master");
        let branches = vec![branch("origin/master", true), branch("origin/main", true)];
        assert_eq!(trunk_branch(&branches).unwrap().name, "origin/main");
        assert!(trunk_branch(&[branch("develop", false)]).is_none());
    }
}
