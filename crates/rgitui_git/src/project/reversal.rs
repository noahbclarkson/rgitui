//! Taking back an operation that already finished.
//!
//! Every reversal records what the operation left behind and checks that it is
//! still so before touching anything: a branch the user has committed to since,
//! or a file edited since, makes it refuse rather than move the wrong thing.
//! None of them discards uncommitted work.

use std::path::Path;

use anyhow::{Context as _, Result};
use git2::Repository;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use rgitui_i18n::{msg, msgp, Message};

use crate::types::*;

use super::local_ops::{format_path_list, index_has_conflicts, run_git};
use super::messages::{error, error_message};
use super::{repo_has_worktree_changes, GitProject, GitProjectEvent, RefreshData};

/// What the stash list calls changes that could not be put back where they
/// were. Git data rather than UI text, so it is not translated.
const SNAPSHOT_MESSAGE: &str = "Discarded changes (rgitui)";

/// Where a checkout's HEAD is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadPosition {
    /// The full name of the branch HEAD is on, `refs/heads/…`. `None` when it
    /// is detached.
    pub branch: Option<String>,
    pub oid: git2::Oid,
}

impl HeadPosition {
    pub(super) fn read(repo: &Repository) -> Option<Self> {
        let head = repo.find_reference("HEAD").ok()?;
        Some(Self {
            branch: head.symbolic_target().ok().flatten().map(str::to_string),
            oid: repo.head().ok()?.target()?,
        })
    }

    fn ref_name(&self) -> &str {
        self.branch.as_deref().unwrap_or("HEAD")
    }

    /// The name a message uses: the branch, or HEAD.
    fn label(&self) -> &str {
        let name = self.ref_name();
        name.strip_prefix("refs/heads/").unwrap_or(name)
    }
}

/// What happens to the index and working tree when HEAD goes back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadRestore {
    /// Nothing: a commit's changes are staged again. If the commit concluded a
    /// merge, the merge is in progress again.
    Commit,
    /// Nothing, for a soft reset: what it left staged matches HEAD again.
    Index,
    /// The index goes back with HEAD, for a mixed reset.
    Unstaged,
    /// The files follow HEAD as in a checkout: edits elsewhere are kept, and
    /// an edit in the way stops it.
    Files,
}

/// An operation that moved HEAD, discarded uncommitted changes, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadMove {
    /// Where the operation left HEAD. It is undone only from there.
    pub after: HeadPosition,
    /// The commit to go back to.
    pub before: git2::Oid,
    pub restore: HeadRestore,
    /// A commit holding the uncommitted changes the operation discarded, made
    /// by `git stash create`. No ref points at it.
    pub discarded: Option<git2::Oid>,
}

impl HeadMove {
    /// The move that took HEAD from `before` to `after`, or `None` when it
    /// did not move or is on another branch now.
    pub fn between(
        before: &HeadPosition,
        after: HeadPosition,
        restore: HeadRestore,
    ) -> Option<Self> {
        (before.branch == after.branch && before.oid != after.oid).then_some(Self {
            after,
            before: before.oid,
            restore,
            discarded: None,
        })
    }
}

/// A commit that was taken back, as far as writing it again needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoneCommit {
    pub message: String,
    /// The commit it had replaced, if it was an amend.
    pub amends: Option<git2::Oid>,
}

impl UndoneCommit {
    /// Reads the commit `head_move` took back. No ref points at it any more,
    /// but git keeps it for weeks.
    pub fn read(worktree_path: &Path, head_move: &HeadMove) -> Option<Self> {
        let repo = Repository::open(worktree_path).ok()?;
        let commit = repo.find_commit(head_move.after.oid).ok()?;
        let added = commit.parent_ids().any(|oid| oid == head_move.before);
        Some(Self {
            message: String::from_utf8_lossy(commit.message_bytes()).into_owned(),
            amends: (!added).then_some(head_move.before),
        })
    }
}

/// A deleted local branch, with what brings it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedBranch {
    pub name: String,
    pub oid: git2::Oid,
    /// Its `branch.<name>.*` settings, such as the upstream it tracked.
    config: Vec<(String, String)>,
}

/// A deleted tag. `oid` is what the ref held: the tag object of an annotated
/// tag, not the commit it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedTag {
    pub name: String,
    pub oid: git2::Oid,
}

/// A stash entry taken out of the stash list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedStash {
    pub oid: git2::Oid,
    pub message: String,
}

/// How to take an operation back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reversal {
    MoveHead(HeadMove),
    RestoreBranch(DeletedBranch),
    RestoreTag(DeletedTag),
    RestoreStash(DroppedStash),
}

/// Why a reversal did not happen.
#[derive(Debug)]
pub struct ReversalError {
    pub error: anyhow::Error,
    /// Whether it can work later, once the user has moved what is in its way.
    /// False when the repository has moved on from what it would undo.
    pub can_retry: bool,
}

impl ReversalError {
    fn stale(message: Message) -> Self {
        Self {
            error: error(message),
            can_retry: false,
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for ReversalError {
    fn from(error: E) -> Self {
        Self {
            error: error.into(),
            can_retry: true,
        }
    }
}

/// Whether `state` is one that git's reset, and so its stash too, ends.
/// It keeps a rebase or bisect.
pub(super) fn reset_ends(state: RepoState) -> bool {
    matches!(
        state,
        RepoState::Merge
            | RepoState::CherryPick
            | RepoState::CherryPickSequence
            | RepoState::Revert
            | RepoState::RevertSequence
    )
}

/// Record the uncommitted changes to tracked files in `worktree_path` as a
/// commit no ref points at, leaving them where they are. `None` when there are
/// none.
pub(super) fn snapshot_changes(worktree_path: &Path) -> Result<Option<git2::Oid>> {
    let output = run_git(worktree_path, &["stash", "create", SNAPSHOT_MESSAGE])?;
    let oid = String::from_utf8_lossy(&output.stdout);
    match oid.trim() {
        "" => Ok(None),
        oid => Ok(Some(git2::Oid::from_str(oid)?)),
    }
}

/// Put `oid` on the stash list.
fn store_stash(repo_path: &Path, oid: git2::Oid, message: &str) -> Result<()> {
    run_git(
        repo_path,
        &["stash", "store", "-q", "-m", message, &oid.to_string()],
    )
    .map(|_| ())
}

/// Delete local branch `name`, returning what brings it back.
pub(super) fn delete_branch_in(repo: &Repository, name: &str) -> Result<DeletedBranch> {
    let mut branch = repo.find_branch(name, git2::BranchType::Local)?;
    let oid = branch.get().peel_to_commit()?.id();
    let config = branch_config(repo, name)?;
    branch.delete()?;
    Ok(DeletedBranch {
        name: name.to_string(),
        oid,
        config,
    })
}

/// The repository's own `branch.<name>.*` settings, which deleting the branch
/// removes.
fn branch_config(repo: &Repository, name: &str) -> Result<Vec<(String, String)>> {
    let config = repo.config()?.open_level(git2::ConfigLevel::Local)?;
    let prefix = format!("branch.{name}.");
    let mut settings = Vec::new();
    config.entries(None)?.for_each(|entry| {
        if !entry.has_value() {
            return;
        }
        if let (Ok(key), Ok(value)) = (entry.name(), entry.value()) {
            // A longer branch name can share the prefix: `a` and `a.b`.
            if key
                .strip_prefix(&prefix)
                .is_some_and(|variable| !variable.contains('.'))
            {
                settings.push((key.to_string(), value.to_string()));
            }
        }
    })?;
    Ok(settings)
}

fn restore_branch(repo: &Repository, branch: &DeletedBranch) -> Result<(), ReversalError> {
    if repo
        .find_branch(&branch.name, git2::BranchType::Local)
        .is_ok()
    {
        return Err(ReversalError::stale(msg!(
            "git.undo.branch_exists",
            branch = &branch.name
        )));
    }
    repo.branch(&branch.name, &repo.find_commit(branch.oid)?, false)?;
    let mut config = repo.config()?.open_level(git2::ConfigLevel::Local)?;
    for (key, value) in &branch.config {
        // Added rather than set, since a branch may merge from several.
        config.set_multivar(key, "^$", value)?;
    }
    Ok(())
}

/// Delete tag `name`, returning what brings it back.
pub(super) fn delete_tag_in(repo: &Repository, name: &str) -> Result<DeletedTag> {
    let oid = repo.refname_to_id(&format!("refs/tags/{name}"))?;
    repo.tag_delete(name)?;
    Ok(DeletedTag {
        name: name.to_string(),
        oid,
    })
}

fn restore_tag(repo: &Repository, tag: &DeletedTag) -> Result<(), ReversalError> {
    let ref_name = format!("refs/tags/{}", tag.name);
    if repo.find_reference(&ref_name).is_ok() {
        return Err(ReversalError::stale(msg!(
            "git.undo.tag_exists",
            tag = &tag.name
        )));
    }
    repo.reference(&ref_name, tag.oid, false, "undo: restore tag")?;
    Ok(())
}

/// Take back `reversal`. Refs and stashes belong to `repo_path`, HEAD and files
/// to `worktree_path`.
fn reverse_in(
    repo_path: &Path,
    worktree_path: &Path,
    reversal: &Reversal,
) -> Result<(), ReversalError> {
    match reversal {
        Reversal::MoveHead(head_move) => move_head_back(worktree_path, head_move),
        Reversal::RestoreBranch(branch) => restore_branch(&Repository::open(repo_path)?, branch),
        Reversal::RestoreTag(tag) => restore_tag(&Repository::open(repo_path)?, tag),
        Reversal::RestoreStash(stash) => Ok(store_stash(repo_path, stash.oid, &stash.message)?),
    }
}

fn move_head_back(worktree_path: &Path, head_move: &HeadMove) -> Result<(), ReversalError> {
    let repo = Repository::open(worktree_path)?;
    let after = &head_move.after;
    if HeadPosition::read(&repo).as_ref() != Some(after) {
        let branch = after.label();
        return Err(ReversalError::stale(match head_move.discarded {
            // They would otherwise be lost with this undo.
            Some(discarded) => {
                store_stash(worktree_path, discarded, SNAPSHOT_MESSAGE)?;
                msg!("git.undo.moved_on_stashed", branch = branch)
            }
            None => msg!("git.undo.moved_on", branch = branch),
        }));
    }
    let state = RepoState::from_git2(repo.state());
    if reset_ends(state) {
        return Err(error(msg!(
            "git.undo.operation_in_progress",
            operation = state.operation()
        ))
        .into());
    }

    let moves = after.oid != head_move.before;
    if moves {
        // The changes go back onto the commit they were made on, so nothing
        // may be left over from the one HEAD is at now.
        if head_move.discarded.is_some() && repo_has_worktree_changes(&repo)? {
            return Err(error(msg!("git.undo.changes_in_way")).into());
        }
        match head_move.restore {
            HeadRestore::Commit => uncommit(&repo, head_move)?,
            HeadRestore::Index => move_ref(&repo, head_move)?,
            HeadRestore::Unstaged => {
                if index_differs_from_head(&repo)? {
                    return Err(error(msg!("git.undo.staged_since")).into());
                }
                move_ref(&repo, head_move)?;
                run_git(worktree_path, &["reset", "-q", "--mixed"])?;
            }
            HeadRestore::Files => {
                let before = repo.find_commit(head_move.before)?.tree_id();
                let current = repo.find_commit(after.oid)?.tree_id();
                // As `git checkout` does first: a file that was only touched
                // is not a local change. It fails when some are really changed.
                run_git(worktree_path, &["update-index", "-q", "--refresh"]).ok();
                read_tree_checkout(worktree_path, current, before, GitOperationKind::Undo)?;
                if let Err(cause) = move_ref(&repo, head_move) {
                    read_tree_checkout(worktree_path, before, current, GitOperationKind::Undo)?;
                    return Err(cause);
                }
            }
        }
    }
    match head_move.discarded {
        Some(discarded) => put_back_discarded(worktree_path, discarded, moves),
        None => Ok(()),
    }
}

/// Move the index and working tree at `workdir` from tree `from` to tree `to`
/// with `git read-tree -m -u`, refusing, as a safe checkout does, to overwrite
/// local changes.
fn read_tree_checkout(
    workdir: &Path,
    from: git2::Oid,
    to: git2::Oid,
    operation: GitOperationKind,
) -> Result<()> {
    let output = super::git_command()
        .current_dir(workdir)
        .args(["read-tree", "-m", "-u", &from.to_string(), &to.to_string()])
        .output()
        .context("Failed to run git read-tree")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let blocked = read_tree_blocked_paths(&stderr);
    if blocked.is_empty() {
        anyhow::bail!("git read-tree failed: {}", stderr.trim());
    }
    Err(error(msgp!(
        "git.error.overwrite_paths",
        blocked.len(),
        operation = operation.name(),
        paths = format_path_list(&blocked)
    )))
}

/// The files `git read-tree -m -u` names as standing in its way: changed
/// tracked files (`Entry '…' not uptodate`, `Entry '…' would be overwritten`)
/// and untracked ones (`Untracked working tree file '…' would be
/// overwritten`).
fn read_tree_blocked_paths(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| {
            let line = line.strip_prefix("error: ")?;
            let quoted = line
                .strip_prefix("Entry '")
                .or_else(|| line.strip_prefix("Untracked working tree file '"))?;
            let (path, _) = quoted.split_once("' ")?;
            Some(path.to_string())
        })
        .collect()
}

/// Point HEAD's ref back at the commit it was at, unless it has moved.
fn move_ref(repo: &Repository, head_move: &HeadMove) -> Result<(), ReversalError> {
    let before = head_move.before.to_string();
    repo.reference_matching(
        head_move.after.ref_name(),
        head_move.before,
        true,
        head_move.after.oid,
        &format!("undo: moving to {before}"),
    )
    .map(|_| ())
    .map_err(|cause| match cause.code() {
        git2::ErrorCode::Modified | git2::ErrorCode::NotFound => {
            ReversalError::stale(msg!("git.undo.moved_on", branch = head_move.after.label()))
        }
        _ => cause.into(),
    })
}

/// Take back a commit, leaving its changes staged. One that concluded a merge
/// puts the merge in progress again: without `MERGE_HEAD` the next commit would
/// have a single parent and the merge would be lost.
fn uncommit(repo: &Repository, head_move: &HeadMove) -> Result<(), ReversalError> {
    let commit = repo.find_commit(head_move.after.oid)?;
    let merged: Vec<String> = commit
        .parent_ids()
        .skip(1)
        .map(|parent| format!("{parent}\n"))
        .collect();
    // An amended merge goes back to a commit that is a merge itself.
    let concluded_merge =
        !merged.is_empty() && commit.parent_id(0).is_ok_and(|id| id == head_move.before);
    if !concluded_merge {
        return move_ref(repo, head_move);
    }
    let written = std::fs::write(repo.path().join("MERGE_MSG"), commit.message_bytes())
        .and_then(|()| std::fs::write(repo.path().join("MERGE_MODE"), ""))
        .and_then(|()| std::fs::write(repo.path().join("MERGE_HEAD"), merged.concat()))
        .map_err(ReversalError::from);
    written
        .and_then(|()| move_ref(repo, head_move))
        .inspect_err(|_| {
            repo.cleanup_state().ok();
        })
}

fn index_differs_from_head(repo: &Repository) -> Result<bool> {
    let head = repo.head()?.peel_to_tree()?;
    let diff = repo.diff_tree_to_index(Some(&head), None, None)?;
    Ok(diff.deltas().len() > 0)
}

/// Put discarded changes back in the working tree, staged as they were where
/// that is possible. When they cannot go back although HEAD has (`moved`), or
/// conflict with later edits, they go to the stash list.
fn put_back_discarded(
    worktree_path: &Path,
    discarded: git2::Oid,
    moved: bool,
) -> Result<(), ReversalError> {
    let id = discarded.to_string();
    let conflicted_before = index_has_conflicts(worktree_path);
    let applied =
        run_git(worktree_path, &["stash", "apply", "-q", "--index", &id]).or_else(|with_index| {
            if index_has_conflicts(worktree_path) {
                return Err(with_index);
            }
            run_git(worktree_path, &["stash", "apply", "-q", &id])
        });
    let Err(cause) = applied else {
        return Ok(());
    };
    log::warn!("could not put the discarded changes {id} back: {cause:#}");
    let conflicted = !conflicted_before && index_has_conflicts(worktree_path);
    if !conflicted && !moved {
        // Nothing was changed: git refuses before touching a file.
        return Err(error(msg!("git.undo.changes_in_way")).into());
    }
    store_stash(worktree_path, discarded, SNAPSHOT_MESSAGE)?;
    Err(ReversalError::stale(if conflicted {
        msg!("git.undo.changes_conflict")
    } else {
        msg!("git.undo.changes_stashed")
    }))
}

impl GitProject {
    /// Where HEAD of `worktree_path` is now. A cheap ref read, taken before an
    /// operation that moves HEAD so that it can be undone.
    pub fn head_position_at(&self, worktree_path: &Path) -> Option<HeadPosition> {
        HeadPosition::read(&Repository::open(worktree_path).ok()?)
    }

    /// Undo an operation named by `label`, if nothing has moved on since.
    /// `done` is what a success reports.
    pub fn reverse_at(
        &mut self,
        reversal: Reversal,
        label: Message,
        done: Message,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), ReversalError>> {
        log::info!("undo: {reversal:?} worktree={}", worktree_path.display());
        let repo_path = self.repo_path.clone();
        let worktree_path = worktree_path.to_path_buf();
        let refresh = self.operation_refresh(&worktree_path);
        let branch_name = self.head_branch_at(&worktree_path);
        let operation_id = self.begin_operation(
            GitOperationKind::Undo,
            msg!("git.undo.running", label = &label),
            None,
            branch_name.clone(),
            cx,
        );
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            // Refreshed whether or not it worked: a reversal that stops
            // part-way still changes the repository.
            let (result, data): (Result<(), ReversalError>, Result<RefreshData>) = cx
                .background_executor()
                .spawn(async move {
                    let result = reverse_in(&repo_path, &worktree_path, &reversal);
                    (result, refresh.gather())
                })
                .await;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    match data {
                        Ok(data) => {
                            this.apply_operation_refresh(data, cx);
                            cx.emit(GitProjectEvent::RepositoryChanged);
                        }
                        Err(e) => log::warn!("refresh after undo failed: {e:#}"),
                    }
                    match &result {
                        Ok(()) => this.complete_op(
                            operation_id,
                            GitOperationKind::Undo,
                            done,
                            (None, None, branch_name),
                            cx,
                        ),
                        Err(failure) => this.fail_op(
                            operation_id,
                            GitOperationKind::Undo,
                            msg!("git.undo.failed", label = &label),
                            error_message(&failure.error),
                            (None, branch_name, false),
                            cx,
                        ),
                    }
                    cx.notify();
                })
            })?;
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::local_ops::{discard_all_in, reset_in, stash_drop_in, stash_save_in};
    use crate::sparse::test_support::{git, porcelain};
    use rgitui_test_support::TempRepo;
    use std::fs;

    #[test]
    fn read_tree_names_tracked_and_untracked_files_in_its_way() {
        let stderr = "error: Entry 'src/a.rs' not uptodate. Cannot merge.\n\
                      error: Entry 'b c.txt' would be overwritten by merge. Cannot merge.\n\
                      error: Untracked working tree file 'new.txt' would be overwritten by merge.\n\
                      fatal: something else\n";
        assert_eq!(
            read_tree_blocked_paths(stderr),
            vec!["src/a.rs", "b c.txt", "new.txt"]
        );
        assert!(read_tree_blocked_paths("fatal: not a tree\n").is_empty());
    }

    fn position(repo: &TempRepo) -> HeadPosition {
        HeadPosition::read(&Repository::open(repo.path()).unwrap()).unwrap()
    }

    fn read(repo: &TempRepo, path: &str) -> String {
        fs::read_to_string(repo.path().join(path)).unwrap()
    }

    fn stash_oids(repo: &TempRepo) -> Vec<String> {
        git(repo.path(), &["stash", "list", "--format=%H"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn undo(repo: &TempRepo, reversal: &Reversal) -> Result<(), ReversalError> {
        reverse_in(repo.path(), repo.path(), reversal)
    }

    /// Three files committed, then `a.txt` changed in a second commit, with the
    /// move between the two.
    fn repo_with_second_commit(restore: HeadRestore) -> (TempRepo, Reversal) {
        let repo = TempRepo::init();
        for path in ["a.txt", "b.txt", "c.txt"] {
            repo.write_file(path, "one\n");
            repo.stage(path);
        }
        repo.commit("first");
        let before = position(&repo);
        repo.commit_file("a.txt", "two\n", "second");
        let head_move = HeadMove::between(&before, position(&repo), restore).unwrap();
        (repo, Reversal::MoveHead(head_move))
    }

    #[test]
    fn undoing_a_commit_leaves_its_changes_staged_and_other_edits_alone() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Commit);
        repo.write_file("b.txt", "edited\n");

        undo(&repo, &reversal).unwrap();

        assert_eq!(porcelain(repo.path()), "M  a.txt\n M b.txt\n");
        let Reversal::MoveHead(head_move) = reversal else {
            unreachable!();
        };
        let undone = UndoneCommit::read(repo.path(), &head_move).unwrap();
        assert_eq!(undone.message.trim_end(), "second");
        assert_eq!(undone.amends, None);
    }

    #[test]
    fn a_commit_is_not_undone_once_the_branch_has_moved_on() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Commit);
        repo.commit_file("b.txt", "two\n", "third");
        let head = repo.head_oid();

        let error = undo(&repo, &reversal).unwrap_err();

        assert!(!error.can_retry);
        assert!(error.error.to_string().contains("has moved on"));
        assert_eq!(repo.head_oid(), head);
    }

    #[test]
    fn a_commit_is_not_undone_on_another_branch_at_the_same_commit() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Commit);
        git(repo.path(), &["checkout", "-qb", "other"]);
        let head = repo.head_oid();

        assert!(!undo(&repo, &reversal).unwrap_err().can_retry);
        assert_eq!(repo.head_oid(), head);
    }

    #[test]
    fn undoing_a_merge_commit_puts_the_merge_in_progress_again() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "first");
        git(repo.path(), &["checkout", "-qb", "side"]);
        let side = repo.commit_file("b.txt", "side\n", "on side");
        git(repo.path(), &["checkout", "-q", "-"]);
        repo.commit_file("c.txt", "main\n", "on main");
        let before = position(&repo);
        git(repo.path(), &["merge", "-q", "--no-edit", "side"]);
        let head_move = HeadMove::between(&before, position(&repo), HeadRestore::Commit).unwrap();

        undo(&repo, &Reversal::MoveHead(head_move)).unwrap();

        assert_eq!(repo.head_oid(), before.oid);
        git(repo.path(), &["commit", "-q", "--no-edit"]);
        let parents = git(repo.path(), &["log", "-1", "--format=%P%n%s"]);
        assert_eq!(
            parents,
            format!("{} {side}\nMerge branch 'side'\n", before.oid)
        );
    }

    #[test]
    fn undoing_a_whole_merge_takes_its_files_away_and_leaves_no_merge() {
        for how in ["--no-ff", "--ff-only"] {
            let repo = TempRepo::init();
            repo.commit_file("a.txt", "one\n", "first");
            git(repo.path(), &["checkout", "-qb", "side"]);
            repo.commit_file("b.txt", "side\n", "on side");
            git(repo.path(), &["checkout", "-q", "-"]);
            repo.write_file("a.txt", "edited\n");
            let before = position(&repo);
            git(repo.path(), &["merge", "-q", "--no-edit", how, "side"]);
            let head_move =
                HeadMove::between(&before, position(&repo), HeadRestore::Files).unwrap();

            undo(&repo, &Reversal::MoveHead(head_move)).unwrap();

            assert_eq!(repo.head_oid(), before.oid, "{how}");
            assert_eq!(repo.repo().state(), git2::RepositoryState::Clean, "{how}");
            assert_eq!(porcelain(repo.path()), " M a.txt\n", "{how}");
        }
    }

    #[test]
    fn undoing_an_amended_merge_does_not_start_a_merge() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "first");
        git(repo.path(), &["checkout", "-qb", "side"]);
        repo.commit_file("b.txt", "side\n", "on side");
        git(repo.path(), &["checkout", "-q", "-"]);
        git(
            repo.path(),
            &["merge", "-q", "--no-ff", "--no-edit", "side"],
        );
        let before = position(&repo);
        git(repo.path(), &["commit", "-q", "--amend", "-m", "reworded"]);
        let head_move = HeadMove::between(&before, position(&repo), HeadRestore::Commit).unwrap();

        undo(&repo, &Reversal::MoveHead(head_move.clone())).unwrap();

        assert_eq!(repo.head_oid(), before.oid);
        assert_eq!(repo.repo().state(), git2::RepositoryState::Clean);
        assert_eq!(
            UndoneCommit::read(repo.path(), &head_move),
            Some(UndoneCommit {
                message: "reworded\n".into(),
                amends: Some(before.oid),
            })
        );
    }

    #[test]
    fn undoing_a_cherry_pick_keeps_edits_to_other_files() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Files);
        repo.write_file("b.txt", "edited\n");
        repo.write_file("c.txt", "staged\n");
        repo.stage("c.txt");
        repo.write_file("new.txt", "untracked\n");

        undo(&repo, &reversal).unwrap();

        assert_eq!(read(&repo, "a.txt"), "one\n");
        assert_eq!(porcelain(repo.path()), " M b.txt\nM  c.txt\n?? new.txt\n");
    }

    #[test]
    fn an_edit_in_the_way_stops_an_undo_before_it_changes_anything() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Files);
        repo.write_file("a.txt", "edited since\n");
        let head = repo.head_oid();

        let error = undo(&repo, &reversal).unwrap_err();

        assert!(error.can_retry);
        assert!(error.error.to_string().contains("a.txt"), "{}", error.error);
        assert_eq!(repo.head_oid(), head);
        assert_eq!(read(&repo, "a.txt"), "edited since\n");
    }

    #[test]
    fn nothing_is_undone_in_the_middle_of_a_merge() {
        let (repo, reversal) = repo_with_second_commit(HeadRestore::Files);
        let git_dir = repo.repo().path();
        fs::write(git_dir.join("MERGE_HEAD"), format!("{}\n", repo.head_oid())).unwrap();
        let head = repo.head_oid();

        assert!(undo(&repo, &reversal).unwrap_err().can_retry);
        assert_eq!(repo.head_oid(), head);
        assert!(git_dir.join("MERGE_HEAD").exists());
    }

    #[test]
    fn a_soft_reset_is_undone_to_a_clean_tree() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Index);
        let head = repo.head_oid();
        let parent = repo.repo().head().unwrap().peel_to_commit().unwrap();
        let target = parent.parent_id(0).unwrap();

        let reversal = reset_in(repo.path(), ResetMode::Soft, Some(target))
            .unwrap()
            .unwrap();
        assert_eq!(porcelain(repo.path()), "M  a.txt\n");
        undo(&repo, &reversal).unwrap();

        assert_eq!(repo.head_oid(), head);
        assert_eq!(porcelain(repo.path()), "");
    }

    #[test]
    fn a_mixed_reset_is_undone_unless_something_was_staged_since() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Unstaged);
        let head = repo.head_oid();
        let commit = repo.repo().head().unwrap().peel_to_commit().unwrap();
        let target = commit.parent_id(0).unwrap();

        let reversal = reset_in(repo.path(), ResetMode::Mixed, Some(target))
            .unwrap()
            .unwrap();
        assert_eq!(porcelain(repo.path()), " M a.txt\n");

        git(repo.path(), &["add", "a.txt"]);
        assert!(undo(&repo, &reversal).unwrap_err().can_retry);
        assert_eq!(repo.head_oid(), target);

        git(repo.path(), &["reset", "-q"]);
        undo(&repo, &reversal).unwrap();
        assert_eq!(repo.head_oid(), head);
        assert_eq!(porcelain(repo.path()), "");
    }

    #[test]
    fn a_hard_reset_is_undone_with_the_changes_it_discarded() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        let head = repo.head_oid();
        let commit = repo.repo().head().unwrap().peel_to_commit().unwrap();
        let target = commit.parent_id(0).unwrap();
        repo.write_file("b.txt", "edited\n");
        repo.write_file("c.txt", "staged\n");
        repo.stage("c.txt");

        let reversal = reset_in(repo.path(), ResetMode::Hard, Some(target))
            .unwrap()
            .unwrap();
        assert_eq!(porcelain(repo.path()), "");
        assert!(stash_oids(&repo).is_empty());
        undo(&repo, &reversal).unwrap();

        assert_eq!(repo.head_oid(), head);
        assert_eq!(read(&repo, "a.txt"), "two\n");
        assert_eq!(porcelain(repo.path()), " M b.txt\nM  c.txt\n");
    }

    #[test]
    fn discarded_changes_survive_when_the_branch_has_moved_on() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        repo.write_file("b.txt", "precious\n");
        let reversal = discard_all_in(repo.path()).unwrap();
        repo.commit_file("c.txt", "three\n", "third");

        let error = undo(&repo, &reversal).unwrap_err();

        assert!(!error.can_retry);
        assert_eq!(stash_oids(&repo).len(), 1);
        assert_eq!(git(repo.path(), &["show", "stash@{0}:b.txt"]), "precious\n");
    }

    #[test]
    fn discard_all_is_undone_beside_later_edits_and_refused_over_them() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        repo.write_file("b.txt", "edited\n");
        repo.write_file("new.txt", "untracked\n");
        let reversal = discard_all_in(repo.path()).unwrap();
        assert_eq!(porcelain(repo.path()), "?? new.txt\n");

        repo.write_file("b.txt", "later\n");
        assert!(undo(&repo, &reversal).unwrap_err().can_retry);
        assert_eq!(read(&repo, "b.txt"), "later\n");

        repo.write_file("b.txt", "one\n");
        repo.write_file("c.txt", "later\n");
        undo(&repo, &reversal).unwrap();
        assert_eq!(read(&repo, "b.txt"), "edited\n");
        assert_eq!(read(&repo, "c.txt"), "later\n");
    }

    #[test]
    fn discard_all_refuses_to_end_a_merge() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        let git_dir = repo.repo().path();
        fs::write(git_dir.join("MERGE_HEAD"), format!("{}\n", repo.head_oid())).unwrap();
        repo.write_file("b.txt", "edited\n");

        assert!(discard_all_in(repo.path()).is_err());
        assert_eq!(read(&repo, "b.txt"), "edited\n");
        assert!(git_dir.join("MERGE_HEAD").exists());
    }

    #[test]
    fn a_reset_leaves_a_bisect_and_a_rebase_in_progress() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        git(repo.path(), &["bisect", "start"]);
        let rebase = repo.repo().path().join("rebase-merge");
        fs::create_dir(&rebase).unwrap();
        fs::write(rebase.join("interactive"), "").unwrap();
        repo.write_file("a.txt", "edited\n");

        reset_in(repo.path(), ResetMode::Hard, None).unwrap();

        assert_eq!(read(&repo, "a.txt"), "two\n");
        assert!(repo.repo().path().join("BISECT_LOG").exists());
        assert!(rebase.join("interactive").exists());
    }

    #[test]
    fn a_reset_stashes_what_a_stopped_merge_had_autostashed() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "first");
        repo.commit_file("b.txt", "one\n", "second");
        git(repo.path(), &["checkout", "-qb", "side"]);
        repo.commit_file("a.txt", "side\n", "on side");
        git(repo.path(), &["checkout", "-q", "-"]);
        repo.commit_file("a.txt", "main\n", "on main");
        repo.write_file("b.txt", "edited\n");
        std::process::Command::new("git")
            .current_dir(repo.path())
            .args(["merge", "-q", "--autostash", "side"])
            .output()
            .unwrap();
        assert!(repo.repo().path().join("MERGE_AUTOSTASH").exists());

        let reversal = reset_in(repo.path(), ResetMode::Hard, None).unwrap();

        assert_eq!(reversal, None, "an ended merge cannot be brought back");
        assert_eq!(git(repo.path(), &["show", "stash@{0}:b.txt"]), "edited\n");
    }

    #[test]
    fn a_reset_that_changes_nothing_offers_no_undo() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        assert_eq!(reset_in(repo.path(), ResetMode::Hard, None).unwrap(), None);
    }

    #[test]
    fn a_restored_branch_tracks_its_upstream_again() {
        let repo = TempRepo::with_commits(2);
        git(repo.path(), &["branch", "feature/x", "HEAD~1"]);
        git(
            repo.path(),
            &["config", "branch.feature/x.remote", "origin"],
        );
        for merged in ["refs/heads/one", "refs/heads/two"] {
            git(
                repo.path(),
                &["config", "--add", "branch.feature/x.merge", merged],
            );
        }
        let config = ["config", "--local", "--get-regexp", "^branch\\.feature"];
        let tip = git(repo.path(), &["rev-parse", "feature/x"]);
        let settings = git(repo.path(), &config);

        let deleted =
            delete_branch_in(&Repository::open(repo.path()).unwrap(), "feature/x").unwrap();
        assert_eq!(git(repo.path(), &["branch", "--list", "feature/x"]), "");
        let reversal = Reversal::RestoreBranch(deleted);
        undo(&repo, &reversal).unwrap();

        assert_eq!(git(repo.path(), &["rev-parse", "feature/x"]), tip);
        assert_eq!(git(repo.path(), &config), settings);
        assert!(!undo(&repo, &reversal).unwrap_err().can_retry);
    }

    #[test]
    fn a_restored_annotated_tag_is_the_same_tag_object() {
        let repo = TempRepo::with_commits(1);
        git(repo.path(), &["tag", "-a", "v1", "-m", "Release one"]);
        let object = git(repo.path(), &["rev-parse", "v1"]);

        let deleted = delete_tag_in(&Repository::open(repo.path()).unwrap(), "v1").unwrap();
        undo(&repo, &Reversal::RestoreTag(deleted)).unwrap();

        assert_eq!(git(repo.path(), &["rev-parse", "v1"]), object);
        assert_eq!(git(repo.path(), &["cat-file", "-t", "v1"]), "tag\n");
    }

    #[test]
    fn a_dropped_stash_comes_back_as_it_was() {
        let (repo, _) = repo_with_second_commit(HeadRestore::Files);
        repo.write_file("b.txt", "older\n");
        let older = stash_save_in(repo.path(), Some("older"), false).unwrap();
        repo.write_file("b.txt", "newer\n");
        let newer = stash_save_in(repo.path(), Some("newer"), false).unwrap();

        let dropped = stash_drop_in(repo.path(), older).unwrap();
        assert!(dropped.message.ends_with("older"), "{}", dropped.message);
        assert_eq!(stash_oids(&repo), [newer.to_string()]);
        undo(&repo, &Reversal::RestoreStash(dropped.clone())).unwrap();

        assert_eq!(stash_oids(&repo), [older.to_string(), newer.to_string()]);
        assert_eq!(
            git(repo.path(), &["stash", "list", "-1", "--format=%gs"]).trim(),
            dropped.message
        );
    }
}
