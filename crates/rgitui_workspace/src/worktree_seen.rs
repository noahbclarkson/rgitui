//! "Changed since you last looked": which worktrees have moved on since the
//! user last inspected or reviewed them.
//!
//! A worktree is remembered as its HEAD commit and a fingerprint of its
//! uncommitted changes. One whose HEAD or changes differ from what was
//! remembered is unseen, and the sidebar, the overview and the repository's
//! tab show a dot for it. Kept in memory for the session only.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use rgitui_git::{WorkingTreeStatus, WorktreeInfo};

/// What a worktree looked like when it was last seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SeenState {
    head: Option<git2::Oid>,
    changes: u64,
}

impl SeenState {
    fn of(worktree: &WorktreeInfo) -> Self {
        Self {
            head: worktree.head_oid,
            changes: changes_fingerprint(worktree.status.as_deref(), worktree.last_modified),
        }
    }
}

/// A hash of a checkout's uncommitted changes: every changed path, its kind
/// and line counts, and the newest edit time, so another edit to a file that
/// was already changed still counts as a change.
fn changes_fingerprint(status: Option<&WorkingTreeStatus>, last_modified: Option<i64>) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Some(status) = status {
        for (staged, files) in [(true, &status.staged), (false, &status.unstaged)] {
            for file in files {
                staged.hash(&mut hasher);
                file.path.hash(&mut hasher);
                file.kind.hash(&mut hasher);
                file.additions.hash(&mut hasher);
                file.deletions.hash(&mut hasher);
            }
        }
    }
    last_modified.hash(&mut hasher);
    hasher.finish()
}

/// The remembered state of every worktree of one repository, by path.
#[derive(Debug, Clone, Default)]
pub(crate) struct SeenWorktrees {
    seen: HashMap<PathBuf, SeenState>,
}

impl SeenWorktrees {
    /// Remembers `worktree` as it is now: the user is looking at it.
    pub fn mark_seen(&mut self, worktree: &WorktreeInfo) {
        self.seen
            .insert(worktree.path.clone(), SeenState::of(worktree));
    }

    /// Takes in a fresh worktree list and returns the paths of the worktrees
    /// that changed since they were last seen.
    ///
    /// A worktree seen for the first time is remembered as it is, so opening
    /// a repository marks nothing; the current checkout, which the user is
    /// working in, never is unseen; a missing one has nothing to look at.
    /// Worktrees no longer listed are forgotten.
    pub fn update(&mut self, worktrees: &[WorktreeInfo]) -> HashSet<PathBuf> {
        self.seen
            .retain(|path, _| worktrees.iter().any(|worktree| &worktree.path == path));
        let mut unseen = HashSet::new();
        for worktree in worktrees {
            // Status is filled in by the refresh; a list without one says
            // nothing about whether the changes moved.
            if worktree.status.is_none() {
                continue;
            }
            if worktree.is_current {
                self.mark_seen(worktree);
                continue;
            }
            match self.seen.get(&worktree.path) {
                None => self.mark_seen(worktree),
                Some(seen) if *seen != SeenState::of(worktree) && !worktree.is_missing => {
                    unseen.insert(worktree.path.clone());
                }
                Some(_) => {}
            }
        }
        unseen
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rgitui_git::{FileChangeKind, FileStatus, RepoState};

    use super::*;

    fn worktree(name: &str, head: u8, files: &[&str]) -> WorktreeInfo {
        WorktreeInfo {
            name: name.into(),
            path: PathBuf::from(format!("/repos/{name}")),
            is_locked: false,
            is_current: false,
            branch: Some(name.into()),
            head_detached: false,
            head_oid: Some(git2::Oid::from_bytes(&[head; 20]).unwrap()),
            status: Some(Arc::new(WorkingTreeStatus {
                staged: Vec::new(),
                unstaged: files
                    .iter()
                    .map(|path| FileStatus {
                        path: PathBuf::from(path),
                        kind: FileChangeKind::Modified,
                        old_path: None,
                        additions: 0,
                        deletions: 0,
                    })
                    .collect(),
                last_modified: None,
            })),
            state: RepoState::Clean,
            last_modified: None,
            is_missing: false,
        }
    }

    #[test]
    fn a_worktree_seen_for_the_first_time_is_not_marked() {
        let mut seen = SeenWorktrees::default();
        assert!(seen.update(&[worktree("agent", 1, &["a.rs"])]).is_empty());
    }

    #[test]
    fn a_new_commit_or_a_new_change_marks_it_until_it_is_looked_at() {
        let mut seen = SeenWorktrees::default();
        seen.update(&[worktree("agent", 1, &[])]);

        let committed = worktree("agent", 2, &[]);
        let unseen = seen.update(std::slice::from_ref(&committed));
        assert!(unseen.contains(&committed.path));

        seen.mark_seen(&committed);
        assert!(seen.update(std::slice::from_ref(&committed)).is_empty());

        let edited = worktree("agent", 2, &["a.rs"]);
        assert!(seen.update(&[edited]).contains(&committed.path));
    }

    #[test]
    fn another_edit_to_an_already_changed_file_counts() {
        let mut seen = SeenWorktrees::default();
        let before = worktree("agent", 1, &["a.rs"]);
        seen.update(std::slice::from_ref(&before));
        let mut after = before.clone();
        after.last_modified = Some(1_700_000_000);
        assert!(seen.update(&[after]).contains(&before.path));
    }

    #[test]
    fn the_current_checkout_and_a_missing_one_are_never_marked() {
        let mut seen = SeenWorktrees::default();
        let mut current = worktree("main", 1, &[]);
        current.is_current = true;
        let mut gone = worktree("gone", 1, &[]);
        seen.update(&[current.clone(), gone.clone()]);

        current.head_oid = Some(git2::Oid::from_bytes(&[9; 20]).unwrap());
        gone.is_missing = true;
        gone.status = Some(Arc::new(WorkingTreeStatus::default()));
        gone.head_oid = None;
        assert!(seen.update(&[current, gone]).is_empty());
    }

    #[test]
    fn a_list_without_status_changes_nothing() {
        let mut seen = SeenWorktrees::default();
        let before = worktree("agent", 1, &[]);
        seen.update(std::slice::from_ref(&before));
        let mut bare = worktree("agent", 2, &[]);
        bare.status = None;
        assert!(seen.update(&[bare]).is_empty());
    }
}
