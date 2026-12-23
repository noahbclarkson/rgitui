//! Staging, unstaging and discarding whole files.
//!
//! Paths are file names here, never patterns: libgit2 and git both read
//! `[id].tsx` as a pattern that also matches `i.tsx`, unless told otherwise.
//! Files with a filter libgit2 cannot run are handed to git (see
//! [`crate::filters`]).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use git2::{
    Delta, ErrorCode, Index, IndexEntry, IndexEntryExtendedFlag, IndexTime, ObjectType, Repository,
};
use rgitui_i18n::msg;

use super::local_ops::count_would_remove;
use super::messages::error;
use super::worktree_patch::{
    capture_worktree_files, snapshots_fit_undo_stack, WorktreeFileSnapshot, WORKTREE_MUTATION_LOCK,
};
use crate::filters;

/// Mode of an index entry that is a submodule link rather than a file.
const GITLINK_MODE: u32 = 0o160000;

/// What is at `path` on disk, without following a link. `None` when nothing is.
fn on_disk(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        // The second: a folder on the way there is now a file.
        Err(cause) if matches!(cause.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(cause) => Err(cause).with_context(|| format!("Failed to inspect {}", path.display())),
    }
}

fn workdir(repo: &Repository) -> Result<&Path> {
    repo.workdir()
        .context("This is a bare repository, so it has no working tree.")
}

/// Whether the index holds a file, rather than a submodule link, at `path`.
fn is_tracked_file(index: &Index, path: &Path) -> bool {
    index
        .get_path(path, 0)
        .is_some_and(|entry| entry.mode != GITLINK_MODE)
}

/// Stage each of `paths` as it is on disk, a missing one as deleted. Refuses
/// when one of them has unresolved conflicts, which staging would mark
/// resolved.
pub(super) fn stage_paths(worktree_path: &Path, paths: &[PathBuf]) -> Result<()> {
    let repo = Repository::open(worktree_path)?;
    let workdir = workdir(&repo)?;
    let mut index = repo.index()?;
    if let Some(path) = paths.iter().find(|path| index.conflict_get(path).is_ok()) {
        return Err(error(msg!(
            "git.error.staging_conflict",
            path = path.display()
        )));
    }
    let mut with_git = Vec::new();
    for path in paths {
        let deleted = match on_disk(&workdir.join(path))? {
            None => true,
            // A folder has taken the file's place. What is in it is untracked
            // and staged separately.
            Some(metadata) => {
                metadata.is_dir()
                    && is_tracked_file(&index, path)
                    && !workdir.join(path).join(".git").exists()
            }
        };
        if deleted {
            index.remove_path(path)?;
        } else if filters::needs_git(&repo, path) {
            with_git.push(path);
        } else {
            index.add_path(path)?;
        }
    }
    index.write()?;
    filters::stage(&repo, &with_git)
}

/// The tree HEAD points at, or `None` on a branch with no commits yet.
fn head_tree(repo: &Repository) -> Result<Option<git2::Tree<'_>>> {
    match repo.head() {
        Ok(head) => Ok(Some(head.peel_to_tree()?)),
        Err(cause) if matches!(cause.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
            Ok(None)
        }
        Err(cause) => Err(cause.into()),
    }
}

/// Put `paths` in the index back to what they are in HEAD, or take them out
/// where HEAD has no such file.
pub(super) fn unstage_paths(worktree_path: &Path, paths: &[PathBuf]) -> Result<()> {
    let repo = Repository::open(worktree_path)?;
    let mut index = repo.index()?;
    let head = head_tree(&repo)?;
    reset_entries(&mut index, head.as_ref(), paths)?;
    index.write()?;
    Ok(())
}

/// Put every staged file in the index back to what it is in HEAD, leaving
/// files with unresolved conflicts as they are.
///
/// Only the index changes. A mixed reset gives the same index, but libgit2's
/// also deletes the state of a merge, rebase, cherry-pick or bisect in
/// progress, which then can be neither continued nor aborted.
pub(super) fn unstage_all_in(worktree_path: &Path) -> Result<()> {
    let repo = Repository::open(worktree_path)?;
    let mut index = repo.index()?;
    let head = head_tree(&repo)?;
    let staged: Vec<PathBuf> = repo
        .diff_tree_to_index(head.as_ref(), Some(&index), None)?
        .deltas()
        .filter(|delta| delta.status() != Delta::Conflicted)
        .filter_map(|delta| {
            let file = delta.new_file();
            file.path()
                .or_else(|| delta.old_file().path())
                .map(Path::to_path_buf)
        })
        .collect();
    reset_entries(&mut index, head.as_ref(), &staged)?;
    index.write()?;
    Ok(())
}

fn reset_entries(
    index: &mut Index,
    head: Option<&git2::Tree<'_>>,
    paths: &[PathBuf],
) -> Result<()> {
    let mut restored = Vec::new();
    for path in paths {
        let committed = match head.map(|tree| tree.get_path(path)) {
            // A folder there is not this file: the file took its place.
            Some(Ok(entry)) => (entry.kind() != Some(ObjectType::Tree)).then_some(entry),
            Some(Err(cause)) if cause.code() != ErrorCode::NotFound => return Err(cause.into()),
            _ => None,
        };
        // A file a sparse checkout leaves out stays left out.
        let left_out = index.get_path(path, 0).map_or(0, |entry| {
            entry.flags_extended & IndexEntryExtendedFlag::SKIP_WORKTREE.bits()
        });
        if index.conflict_get(path).is_ok() {
            index.conflict_remove(path)?;
        }
        match committed {
            Some(entry) => restored.push(IndexEntry {
                // No timestamps: the file on disk may differ from this.
                ctime: IndexTime::new(0, 0),
                mtime: IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: entry.filemode() as u32,
                uid: 0,
                gid: 0,
                file_size: 0,
                id: entry.id(),
                flags: 0,
                flags_extended: left_out,
                path: filters::git_path(path),
            }),
            None if index.get_path(path, 0).is_some() => index.remove_path(path)?,
            None => {}
        }
    }
    // After every removal: a file and a folder of the same name cannot both be
    // in the index.
    for entry in &restored {
        index.add(entry)?;
    }
    Ok(())
}

/// Throw away what `paths` have on disk that is not staged: a tracked file
/// goes back to its staged version, which is HEAD's when nothing is staged,
/// and an untracked one is deleted.
///
/// Returns what the files held, for undo. Empty when that is too large to
/// keep or is not a regular file.
pub(super) fn discard_paths(
    worktree_path: &Path,
    paths: &[PathBuf],
) -> Result<Vec<WorktreeFileSnapshot>> {
    let repo = Repository::open(worktree_path)?;
    let workdir = workdir(&repo)?;
    let index = repo.index()?;

    let mut tracked = Vec::new();
    let mut untracked = Vec::new();
    // Everything is checked before anything is changed.
    for path in paths {
        if index.conflict_get(path).is_ok() {
            return Err(error(msg!(
                "git.error.discard_conflict",
                path = path.display()
            )));
        }
        let is_folder = on_disk(&workdir.join(path))?.is_some_and(|metadata| metadata.is_dir());
        if index.get_path(path, 0).is_none() {
            // Status lists every file in an untracked folder, so a folder here
            // is a repository of its own.
            if is_folder {
                return Err(error(msg!(
                    "git.error.discard_folder",
                    path = path.display()
                )));
            }
            untracked.push(path);
        } else {
            // Writing the file would delete the folder in its place, with
            // files that were not asked about.
            if is_folder && is_tracked_file(&index, path) {
                return Err(error(msg!(
                    "git.error.discard_folder",
                    path = path.display()
                )));
            }
            tracked.push(path);
        }
    }

    let _mutation_guard = WORKTREE_MUTATION_LOCK.lock();
    let before = capture_worktree_files(workdir, paths);
    filters::restore_from_index(&repo, &tracked)?;
    for path in untracked {
        let full = workdir.join(path);
        match std::fs::remove_file(&full) {
            Err(cause) if cause.kind() != ErrorKind::NotFound => {
                return Err(cause).with_context(|| format!("Failed to delete {}", full.display()));
            }
            _ => {}
        }
    }

    let snapshots: Vec<WorktreeFileSnapshot> = before
        .zip(capture_worktree_files(workdir, paths))
        .map(|(before, after)| {
            paths
                .iter()
                .zip(before.into_iter().zip(after))
                .map(|(path, (before, expected_after))| WorktreeFileSnapshot {
                    path: path.clone(),
                    before,
                    expected_after,
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(if snapshots_fit_undo_stack(&snapshots) {
        snapshots
    } else {
        Vec::new()
    })
}

/// Delete every untracked file and folder in `worktree_path`, returning how
/// many there were. Ignored files stay, and so do repositories and worktrees
/// inside this one: git skips those unless forced twice.
pub(super) fn clean_untracked_in(worktree_path: &Path) -> Result<usize> {
    let clean = |args: &[&str]| -> Result<std::process::Output> {
        let output = crate::git_command()
            .current_dir(worktree_path)
            .arg("clean")
            .args(args)
            .output()
            .context("Failed to run git clean")?;
        if !output.status.success() {
            anyhow::bail!(
                "git clean failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output)
    };
    // `git clean -n` reports what it would remove on stdout.
    let count = count_would_remove(&String::from_utf8_lossy(&clean(&["-n", "-fd"])?.stdout));
    if count > 0 {
        clean(&["-fd"])?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::super::worktree_patch::{restore_worktree_files, MAX_UNDO_SNAPSHOT_BYTES};
    use super::*;
    use crate::filters::test_support::filtered_repo;
    use crate::sparse::test_support::{git, porcelain, sparse_repo};
    use rgitui_test_support::TempRepo;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn read(repo: &TempRepo, name: &str) -> String {
        std::fs::read_to_string(repo.path().join(name)).unwrap()
    }

    fn staged(repo: &TempRepo, name: &str) -> String {
        git(repo.path(), &["show", &format!(":{name}")])
    }

    /// `[id].tsx`, `i.tsx` and `d.tsx`, committed and then changed.
    fn repo_with_bracketed_names() -> TempRepo {
        let repo = TempRepo::init();
        for name in ["[id].tsx", "i.tsx", "d.tsx"] {
            repo.commit_file(name, "one\n", name);
        }
        for name in ["[id].tsx", "i.tsx", "d.tsx"] {
            repo.write_file(name, "two\n");
        }
        repo
    }

    // ── Discard ───────────────────────────────────────────────────

    #[test]
    fn discarding_keeps_what_is_staged() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "committed\n", "initial");
        repo.write_file("a.txt", "staged\n");
        repo.stage("a.txt");
        repo.write_file("a.txt", "unstaged\n");

        discard_paths(repo.path(), &paths(&["a.txt"])).unwrap();

        assert_eq!(read(&repo, "a.txt"), "staged\n");
        assert_eq!(porcelain(repo.path()), "M  a.txt\n");
    }

    #[test]
    fn discarding_edits_to_a_newly_added_file_keeps_the_file() {
        let repo = TempRepo::with_commits(1);
        repo.write_file("new.txt", "staged\n");
        repo.stage("new.txt");
        repo.write_file("new.txt", "unstaged\n");

        discard_paths(repo.path(), &paths(&["new.txt"])).unwrap();

        assert_eq!(read(&repo, "new.txt"), "staged\n");
        assert_eq!(porcelain(repo.path()), "A  new.txt\n");
    }

    #[test]
    fn discarding_a_deletion_brings_the_file_back() {
        let repo = TempRepo::init();
        repo.commit_file("dir/a.txt", "committed\n", "initial");
        std::fs::remove_dir_all(repo.path().join("dir")).unwrap();

        discard_paths(repo.path(), &paths(&["dir/a.txt"])).unwrap();

        assert_eq!(read(&repo, "dir/a.txt"), "committed\n");
        assert_eq!(porcelain(repo.path()), "");
    }

    #[test]
    fn discarding_takes_the_name_literally() {
        let repo = repo_with_bracketed_names();
        discard_paths(repo.path(), &paths(&["[id].tsx"])).unwrap();
        assert_eq!(read(&repo, "[id].tsx"), "one\n");
        assert_eq!(read(&repo, "i.tsx"), "two\n");
        assert_eq!(read(&repo, "d.tsx"), "two\n");
    }

    #[test]
    fn discarding_works_before_the_first_commit() {
        let repo = TempRepo::init();
        repo.write_file("a.txt", "staged\n");
        repo.stage("a.txt");
        repo.write_file("a.txt", "unstaged\n");
        repo.write_file("b.txt", "untracked\n");

        discard_paths(repo.path(), &paths(&["a.txt", "b.txt"])).unwrap();

        assert_eq!(read(&repo, "a.txt"), "staged\n");
        assert_eq!(porcelain(repo.path()), "A  a.txt\n");
    }

    #[test]
    fn a_discard_can_be_undone() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "committed\n", "initial");
        repo.commit_file("gone.txt", "gone\n", "second");
        repo.write_file("a.txt", "edited\n");
        repo.write_file("dir/new.txt", "untracked\n");
        std::fs::remove_file(repo.path().join("gone.txt")).unwrap();
        let before = porcelain(repo.path());

        let snapshots =
            discard_paths(repo.path(), &paths(&["a.txt", "dir/new.txt", "gone.txt"])).unwrap();
        assert_eq!(porcelain(repo.path()), "");
        assert_eq!(snapshots.len(), 3);

        restore_worktree_files(repo.path(), &snapshots).unwrap();
        assert_eq!(read(&repo, "a.txt"), "edited\n");
        assert_eq!(read(&repo, "dir/new.txt"), "untracked\n");
        assert_eq!(porcelain(repo.path()), before);
    }

    #[test]
    fn a_large_file_is_discarded_without_undo() {
        let repo = TempRepo::with_commits(1);
        repo.write_file_bytes("big.bin", &vec![7; MAX_UNDO_SNAPSHOT_BYTES + 1]);
        let snapshots = discard_paths(repo.path(), &paths(&["big.bin"])).unwrap();
        assert!(snapshots.is_empty());
        assert!(!repo.path().join("big.bin").exists());
    }

    #[test]
    fn discarding_refuses_a_repository_inside_the_working_tree() {
        let repo = TempRepo::with_commits(1);
        repo.write_file("nested/work.txt", "someone's work\n");
        Repository::init(repo.path().join("nested")).unwrap();

        let error = discard_paths(repo.path(), &paths(&["nested/"])).unwrap_err();

        assert!(error.to_string().contains("nested"), "{error}");
        assert_eq!(read(&repo, "nested/work.txt"), "someone's work\n");
    }

    #[test]
    fn cleaning_keeps_a_repository_inside_the_working_tree() {
        let repo = TempRepo::with_commits(1);
        repo.write_file("scratch.txt", "scratch\n");
        repo.write_file("junk/a.txt", "junk\n");
        repo.write_file("nested/work.txt", "someone's work\n");
        Repository::init(repo.path().join("nested")).unwrap();

        assert_eq!(clean_untracked_in(repo.path()).unwrap(), 2);

        assert!(!repo.path().join("scratch.txt").exists());
        assert!(!repo.path().join("junk").exists());
        assert_eq!(read(&repo, "nested/work.txt"), "someone's work\n");
        assert_eq!(clean_untracked_in(repo.path()).unwrap(), 0);
    }

    #[test]
    fn discarding_a_replaced_file_keeps_the_folder_in_its_place() {
        let repo = TempRepo::init();
        repo.commit_file("a", "file\n", "initial");
        std::fs::remove_file(repo.path().join("a")).unwrap();
        repo.write_file("a/new.txt", "new\n");

        discard_paths(repo.path(), &paths(&["a"])).unwrap_err();
        assert_eq!(read(&repo, "a/new.txt"), "new\n");
    }

    #[test]
    fn discarding_a_conflicted_file_is_refused() {
        let repo = repo_stopped_on_a_merge();
        let before = read(&repo, "a.txt");
        discard_paths(repo.path(), &paths(&["a.txt"])).unwrap_err();
        assert_eq!(read(&repo, "a.txt"), before);
    }

    #[test]
    fn discarding_applies_the_smudge_filter() {
        let repo = filtered_repo();
        repo.write_file("a.up", "hello\n");
        stage_paths(repo.path(), &paths(&["a.up"])).unwrap();
        git(repo.path(), &["commit", "-q", "-m", "add a.up"]);
        repo.write_file("a.up", "edited\n");

        discard_paths(repo.path(), &paths(&["a.up"])).unwrap();

        assert_eq!(read(&repo, "a.up"), "hello\n");
        assert_eq!(porcelain(repo.path()), "");
    }

    #[cfg(unix)]
    #[test]
    fn discarding_an_untracked_dangling_link_deletes_the_link() {
        let repo = TempRepo::with_commits(1);
        let link = repo.path().join("link");
        std::os::unix::fs::symlink("nowhere", &link).unwrap();
        discard_paths(repo.path(), &paths(&["link"])).unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
    }

    // ── Stage ─────────────────────────────────────────────────────

    #[cfg(unix)]
    #[test]
    fn staging_a_changed_dangling_link_stages_the_link() {
        let repo = TempRepo::init();
        let link = repo.path().join("link");
        std::os::unix::fs::symlink("nowhere", &link).unwrap();
        repo.stage("link");
        repo.commit("initial");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("nowhere2", &link).unwrap();

        stage_paths(repo.path(), &paths(&["link"])).unwrap();

        assert_eq!(porcelain(repo.path()), "M  link\n");
        assert_eq!(staged(&repo, "link"), "nowhere2");
    }

    #[test]
    fn staging_stores_what_the_clean_filter_makes_of_a_file() {
        let repo = filtered_repo();
        repo.write_file("a.up", "hello\n");
        repo.write_file("b.txt", "hello\n");

        stage_paths(repo.path(), &paths(&["a.up", "b.txt"])).unwrap();

        assert_eq!(staged(&repo, "a.up"), "HELLO\n");
        assert_eq!(staged(&repo, "b.txt"), "hello\n");
        assert_eq!(porcelain(repo.path()), "A  a.up\nA  b.txt\n");
    }

    #[test]
    fn staging_everything_applies_the_clean_filter_too() {
        let repo = filtered_repo();
        repo.write_file("a.up", "hello\n");
        repo.write_file("b.txt", "hello\n");

        super::super::local_ops::stage_all_in(repo.path()).unwrap();

        assert_eq!(staged(&repo, "a.up"), "HELLO\n");
        assert_eq!(porcelain(repo.path()), "A  a.up\nA  b.txt\n");
    }

    #[test]
    fn staging_a_deletion_and_a_file_a_folder_replaced() {
        let repo = TempRepo::init();
        repo.commit_file("a", "file\n", "initial");
        repo.commit_file("b.txt", "file\n", "second");
        std::fs::remove_file(repo.path().join("a")).unwrap();
        std::fs::remove_file(repo.path().join("b.txt")).unwrap();
        repo.write_file("a/new.txt", "new\n");

        stage_paths(repo.path(), &paths(&["a", "b.txt"])).unwrap();

        assert_eq!(porcelain(repo.path()), "D  a\nD  b.txt\n?? a/\n");
    }

    // ── Unstage ───────────────────────────────────────────────────

    #[test]
    fn unstaging_takes_the_name_literally() {
        let repo = repo_with_bracketed_names();
        for name in ["[id].tsx", "i.tsx", "d.tsx"] {
            repo.stage(name);
        }
        unstage_paths(repo.path(), &paths(&["[id].tsx"])).unwrap();
        assert_eq!(porcelain(repo.path()), " M [id].tsx\nM  d.tsx\nM  i.tsx\n");
    }

    #[test]
    fn unstaging_everything_leaves_the_working_tree_alone() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "initial");
        repo.commit_file("dir/b.txt", "one\n", "second");
        repo.write_file("a.txt", "two\n");
        repo.stage("a.txt");
        repo.write_file("new.txt", "new\n");
        repo.stage("new.txt");
        git(repo.path(), &["rm", "-q", "--cached", "dir/b.txt"]);

        unstage_all_in(repo.path()).unwrap();

        assert_eq!(porcelain(repo.path()), " M a.txt\n?? new.txt\n");
        assert_eq!(read(&repo, "a.txt"), "two\n");
    }

    #[test]
    fn unstaging_everything_works_before_the_first_commit() {
        let repo = TempRepo::init();
        repo.write_file("a.txt", "one\n");
        repo.stage("a.txt");
        unstage_all_in(repo.path()).unwrap();
        assert_eq!(porcelain(repo.path()), "?? a.txt\n");
    }

    #[test]
    fn unstaging_a_file_a_folder_replaced_puts_the_file_back() {
        let repo = TempRepo::init();
        repo.commit_file("a", "file\n", "initial");
        std::fs::remove_file(repo.path().join("a")).unwrap();
        repo.write_file("a/new.txt", "new\n");
        git(repo.path(), &["add", "-A"]);

        unstage_all_in(repo.path()).unwrap();

        assert_eq!(git(repo.path(), &["ls-files"]), "a\n");
    }

    #[test]
    fn unstaging_a_folder_a_file_replaced_puts_its_files_back() {
        let replaced = || {
            let repo = TempRepo::init();
            repo.commit_file("a/one.txt", "one\n", "initial");
            std::fs::remove_dir_all(repo.path().join("a")).unwrap();
            repo.write_file("a", "file\n");
            git(repo.path(), &["add", "-A"]);
            repo
        };
        let index = |repo: &TempRepo| git(repo.path(), &["ls-files", "-s"]);

        let repo = replaced();
        unstage_all_in(repo.path()).unwrap();
        assert!(index(&repo).ends_with("\ta/one.txt\n"));
        assert_eq!(read(&repo, "a"), "file\n");

        // Each row of the staged list on its own, in either order.
        let repo = replaced();
        unstage_paths(repo.path(), &["a".into()]).unwrap();
        assert_eq!(index(&repo), "");
        unstage_paths(repo.path(), &["a/one.txt".into()]).unwrap();
        assert!(index(&repo).ends_with("\ta/one.txt\n"));

        let repo = replaced();
        unstage_paths(repo.path(), &["a/one.txt".into()]).unwrap();
        assert!(index(&repo).ends_with("\ta/one.txt\n"));
    }

    #[test]
    fn unstaging_everything_keeps_the_sparse_checkout_and_its_files_out() {
        let repo = sparse_repo();
        repo.write_file("keep/a.txt", "changed\n");
        git(repo.path(), &["add", "keep/a.txt"]);
        unstage_all_in(repo.path()).unwrap();
        assert_eq!(porcelain(repo.path()), " M keep/a.txt\n");
        assert_eq!(
            git(repo.path(), &["ls-files", "-t", "drop"]),
            "S drop/b.txt\nS drop/c.txt\n"
        );
    }

    /// `a.txt` changed on both `main` and `topic`, with `b.txt` new on
    /// `topic`, stopped while merging `topic`.
    fn repo_stopped_on_a_merge() -> TempRepo {
        let repo = diverged_repo();
        run_stopping(&repo, &["merge", "topic"]);
        repo
    }

    fn diverged_repo() -> TempRepo {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "base\n", "base");
        git(repo.path(), &["checkout", "-q", "-b", "topic"]);
        repo.write_file("a.txt", "topic\n");
        repo.write_file("b.txt", "topic\n");
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-q", "-m", "topic"]);
        git(repo.path(), &["checkout", "-q", "main"]);
        repo.write_file("a.txt", "main\n");
        git(repo.path(), &["commit", "-q", "-a", "-m", "main"]);
        repo
    }

    /// Run a git command that is expected to stop on a conflict.
    fn run_stopping(repo: &TempRepo, args: &[&str]) {
        let output = crate::git_command()
            .current_dir(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "git {args:?} did not stop");
    }

    #[test]
    fn unstaging_everything_keeps_a_merge_in_progress() {
        let repo = repo_stopped_on_a_merge();
        unstage_all_in(repo.path()).unwrap();
        // The conflict still has to be resolved; the rest is unstaged.
        assert_eq!(porcelain(repo.path()), "UU a.txt\n?? b.txt\n");
        assert_eq!(repo.repo().state(), git2::RepositoryState::Merge);

        stage_all(&repo);
        unstage_all_in(repo.path()).unwrap();
        assert_eq!(porcelain(repo.path()), " M a.txt\n?? b.txt\n");
        assert_eq!(repo.repo().state(), git2::RepositoryState::Merge);
    }

    fn stage_all(repo: &TempRepo) {
        git(repo.path(), &["add", "-A"]);
    }

    #[test]
    fn unstaging_everything_keeps_a_rebase_in_progress() {
        let repo = diverged_repo();
        run_stopping(&repo, &["rebase", "topic"]);
        repo.write_file("a.txt", "resolved\n");
        stage_all(&repo);

        unstage_all_in(repo.path()).unwrap();

        assert!(repo.path().join(".git/rebase-merge").is_dir());
        stage_all(&repo);
        git(
            repo.path(),
            &["-c", "core.editor=true", "rebase", "--continue"],
        );
        assert_eq!(read(&repo, "a.txt"), "resolved\n");
    }

    #[test]
    fn unstaging_everything_keeps_a_bisect_in_progress() {
        let repo = TempRepo::init();
        for n in 0..4 {
            repo.commit_file("a.txt", &format!("{n}\n"), &format!("commit {n}"));
        }
        git(repo.path(), &["bisect", "start", "HEAD", "HEAD~3"]);
        repo.write_file("a.txt", "edited\n");
        stage_all(&repo);

        unstage_all_in(repo.path()).unwrap();

        assert_eq!(repo.repo().state(), git2::RepositoryState::Bisect);
    }
}
