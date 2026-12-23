//! Sparse checkouts, which libgit2 does not understand.
//!
//! `git sparse-checkout` (and `git update-index --skip-worktree`) marks index
//! entries *skip-worktree*: git keeps them in the index but not on disk, and
//! reports nothing about them. libgit2 honours the bit only for a file that is
//! still on disk. One that is missing, which is every file a sparse checkout
//! leaves out, comes back from a status walk as deleted in the working tree,
//! and the operations built on that walk act on it: *Stage All* stages the
//! deletion, a stash records it and then writes every left-out file back to
//! disk, and a checkout refuses to touch a file that is not there.
//!
//! Status readers filter the false deletions out with [`StatusFilter`]; the
//! operations that write the working tree go through the git CLI instead
//! while [`is_sparse`] says the checkout has such entries.

use std::collections::HashSet;
use std::path::Path;

use git2::{Index, IndexEntry, IndexEntryExtendedFlag, Repository, Status, StatusEntry, Statuses};

/// Whether git keeps `entry` out of the working tree.
pub(crate) fn is_skip_worktree(entry: &IndexEntry) -> bool {
    IndexEntryExtendedFlag::from_bits_truncate(entry.flags_extended).is_skip_worktree()
}

/// Whether any entry of `repo`'s index is kept out of the working tree: a
/// sparse checkout, or a file marked with `git update-index --skip-worktree`.
/// A repository without an index (bare, or unreadable) is not sparse.
pub(crate) fn is_sparse(repo: &Repository) -> bool {
    repo.index()
        .is_ok_and(|index| index.iter().any(|entry| is_skip_worktree(&entry)))
}

/// The paths, as the index stores them, that git keeps out of the working tree.
pub(crate) fn skip_worktree_paths(index: &Index) -> HashSet<Vec<u8>> {
    index
        .iter()
        .filter(is_skip_worktree)
        .map(|entry| entry.path)
        .collect()
}

/// Takes the deletions libgit2 reports for skip-worktree files, and the changes
/// it sees in files it cannot run the filters of (see [`crate::filters`]), out
/// of a status walk, so it says what `git status` says.
pub(crate) struct StatusFilter {
    /// Read only when the walk reports a deletion: without one there is
    /// nothing to take out, and a large index is not worth reading for it.
    index: Option<Index>,
    /// Files reported as modified that git finds unchanged.
    unchanged: HashSet<String>,
}

impl StatusFilter {
    pub(crate) fn new(repo: &Repository, statuses: &Statuses<'_>) -> Self {
        let any_deleted = statuses
            .iter()
            .any(|entry| entry.status().contains(Status::WT_DELETED));
        Self {
            index: any_deleted.then(|| repo.index().ok()).flatten(),
            unchanged: crate::filters::unchanged_paths(repo, statuses),
        }
    }

    /// `entry`'s status, without a working-tree change git would not report.
    /// Empty when that change was all there was.
    pub(crate) fn status(&self, entry: &StatusEntry<'_>) -> Status {
        let mut status = entry.status();
        if status.contains(Status::WT_MODIFIED)
            && entry.path().is_ok_and(|path| self.unchanged.contains(path))
        {
            status -= Status::WT_MODIFIED;
        }
        if !status.contains(Status::WT_DELETED) {
            return status;
        }
        let skipped = match (&self.index, entry.path()) {
            (Some(index), Ok(path)) => index
                .get_path(Path::new(path), 0)
                .is_some_and(|entry| is_skip_worktree(&entry)),
            _ => false,
        };
        if skipped {
            status - Status::WT_DELETED
        } else {
            status
        }
    }

    /// How many entries of `statuses` git would report.
    pub(crate) fn count(&self, statuses: &Statuses<'_>) -> usize {
        statuses
            .iter()
            .filter(|entry| !self.status(entry).is_empty())
            .count()
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::process::Command;

    use rgitui_test_support::TempRepo;

    /// Run git in `dir`, panicking with its stderr when it fails.
    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A repository with `keep/a.txt`, `drop/b.txt`, `drop/c.txt` and
    /// `top.txt` committed, a branch `other` at the same commit, and a sparse
    /// checkout of `keep`: `drop/` is in the index but not on disk.
    pub(crate) fn sparse_repo() -> TempRepo {
        let repo = TempRepo::init();
        for (path, contents) in [
            ("keep/a.txt", "a\n"),
            ("drop/b.txt", "b\n"),
            ("drop/c.txt", "c\n"),
            ("top.txt", "t\n"),
        ] {
            repo.write_file(path, contents);
            repo.stage(path);
        }
        repo.commit("initial");
        git(repo.path(), &["branch", "other"]);
        git(repo.path(), &["sparse-checkout", "set", "keep"]);
        assert!(!repo.path().join("drop/b.txt").exists());
        repo
    }

    /// What `git status --porcelain` prints: empty when git sees no changes.
    pub(crate) fn porcelain(dir: &Path) -> String {
        git(dir, &["status", "--porcelain"])
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::sparse_repo;
    use super::*;
    use rgitui_test_support::TempRepo;

    #[test]
    fn a_sparse_checkout_is_sparse_and_an_ordinary_one_is_not() {
        let sparse = sparse_repo();
        assert!(is_sparse(&Repository::open(sparse.path()).unwrap()));

        let plain = TempRepo::init();
        plain.commit_file("a.txt", "a\n", "initial");
        assert!(!is_sparse(&Repository::open(plain.path()).unwrap()));
    }

    #[test]
    fn the_files_a_sparse_checkout_leaves_out_are_not_deleted() {
        let repo = sparse_repo();
        let git2_repo = Repository::open(repo.path()).unwrap();
        let statuses = git2_repo.statuses(None).unwrap();
        // libgit2 itself still reports them, which is what is being filtered.
        assert!(statuses
            .iter()
            .any(|entry| entry.status().contains(Status::WT_DELETED)));

        let filter = StatusFilter::new(&git2_repo, &statuses);
        assert_eq!(filter.count(&statuses), 0);
    }

    #[test]
    fn a_file_really_deleted_inside_the_sparse_checkout_still_is() {
        let repo = sparse_repo();
        std::fs::remove_file(repo.path().join("keep/a.txt")).unwrap();
        let git2_repo = Repository::open(repo.path()).unwrap();
        let statuses = git2_repo.statuses(None).unwrap();
        let filter = StatusFilter::new(&git2_repo, &statuses);

        let shown: Vec<_> = statuses
            .iter()
            .filter(|entry| !filter.status(entry).is_empty())
            .map(|entry| (entry.path().unwrap().to_string(), filter.status(&entry)))
            .collect();
        assert_eq!(shown, vec![("keep/a.txt".to_string(), Status::WT_DELETED)]);
    }

    #[test]
    fn a_staged_change_to_a_left_out_file_is_kept() {
        let repo = sparse_repo();
        // Stage a change to a file outside the sparse checkout without
        // putting it on disk, as `git update-index --cacheinfo` can.
        let git2_repo = Repository::open(repo.path()).unwrap();
        let mut index = git2_repo.index().unwrap();
        let mut entry = index.get_path(Path::new("drop/b.txt"), 0).unwrap();
        entry.id = git2_repo.blob(b"staged\n").unwrap();
        index.add(&entry).unwrap();
        index.write().unwrap();

        let statuses = git2_repo.statuses(None).unwrap();
        let filter = StatusFilter::new(&git2_repo, &statuses);
        let staged = statuses
            .iter()
            .find(|entry| entry.path() == Ok("drop/b.txt"))
            .map(|entry| filter.status(&entry))
            .unwrap();
        assert_eq!(staged, Status::INDEX_MODIFIED);
    }

    #[test]
    fn the_left_out_paths_are_read_from_the_index() {
        let repo = sparse_repo();
        let index = Repository::open(repo.path()).unwrap().index().unwrap();
        let mut paths: Vec<_> = skip_worktree_paths(&index).into_iter().collect();
        paths.sort();
        assert_eq!(
            paths,
            // Cone mode keeps the files at the top level on disk.
            vec![b"drop/b.txt".to_vec(), b"drop/c.txt".to_vec()]
        );
    }
}
