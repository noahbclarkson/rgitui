use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::types::CommitInfo;

use super::refresh::{commit_log_format, parse_git_log_records, LOG_FIELD_SEP, LOG_RECORD_SEP};

/// Maximum number of commits to return for file history.
const MAX_FILE_HISTORY: usize = 100;

/// A commit in a file's history.
#[derive(Debug, Clone)]
pub struct FileHistoryEntry {
    pub commit: CommitInfo,
    /// Where the file was in this commit, which a rename since makes
    /// different from where it is now.
    pub path: PathBuf,
}

/// Get commit history for a specific file.
///
/// Uses `git log -- <path>` which leverages git's built-in pathspec
/// optimization (tree-diff pruning) and is orders of magnitude faster
/// than walking all commits and diffing each tree manually.
pub fn compute_file_history(
    repo_path: &Path,
    file_path: &Path,
    limit: usize,
) -> Result<Vec<FileHistoryEntry>> {
    compute_file_history_at(repo_path, file_path, limit, None)
}

/// Get commit history for a file, optionally stopping at a selected commit.
///
/// Supplying a start commit keeps history consistent with a commit diff instead
/// of accidentally showing changes that happened later on the current branch.
///
/// Every field comes from `git log`'s own output, in the format the commit
/// list uses, rather than from looking each commit up again.
///
/// The history follows the file across renames (`--follow`), so a file that
/// was moved still shows the commits from before the move.
pub fn compute_file_history_at(
    repo_path: &Path,
    file_path: &Path,
    limit: usize,
    start_oid: Option<git2::Oid>,
) -> Result<Vec<FileHistoryEntry>> {
    let limit = limit.min(MAX_FILE_HISTORY);
    let file_str = file_path.to_string_lossy();

    let mut args = vec![
        // A name like `[id].tsx` is a pattern to git otherwise. Given here and
        // not in `git_command`, because hooks inherit it.
        "--literal-pathspecs".to_string(),
        "-c".to_string(),
        "core.quotePath=false".to_string(),
        "log".to_string(),
        "--follow".to_string(),
        "--name-only".to_string(),
        format!("--format={}", commit_log_format()),
        format!("-{}", limit),
    ];
    if let Some(oid) = start_oid {
        args.push(oid.to_string());
    }
    args.push("--".to_string());
    args.push(file_str.into_owned());

    let output = super::git_command()
        .args(&args)
        .current_dir(repo_path)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git log failed: {}", stderr.trim());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let paths = paths_by_commit(&stdout);
    // The newest commits first: one that names no file, as a merge does, had
    // it where the commit after it did.
    let mut path = file_path.to_path_buf();
    // File history carries no ref labels.
    Ok(parse_git_log_records(&stdout, &HashMap::new())
        .into_iter()
        .map(|mut commit| {
            // A fixed width, where `%h` grows to stay unambiguous.
            commit.short_id = format!("{:.7}", commit.oid);
            if let Some(named) = paths.get(&commit.oid) {
                path = PathBuf::from(named);
            }
            FileHistoryEntry {
                commit,
                path: path.clone(),
            }
        })
        .collect())
}

/// The file `--name-only` lists after each commit's record. A name git quotes
/// even so, having a quote or a control character in it, is left out.
fn paths_by_commit(stdout: &str) -> HashMap<git2::Oid, &str> {
    stdout
        .split(LOG_RECORD_SEP)
        .filter_map(|record| {
            let (oid, _) = record.split_once(LOG_FIELD_SEP)?;
            let (_, names) = record.rsplit_once(LOG_FIELD_SEP)?;
            let name = names.lines().find(|line| !line.is_empty())?;
            let oid = git2::Oid::from_str(oid.trim()).ok()?;
            (!name.starts_with('"')).then_some((oid, name))
        })
        .collect()
}

use gpui::{AsyncApp, Context, Task, WeakEntity};

use super::GitProject;

impl GitProject {
    /// Get commit history for a specific file.
    pub fn file_history(&self, file_path: &Path, limit: usize) -> Result<Vec<FileHistoryEntry>> {
        compute_file_history(self.repo_path(), file_path, limit)
    }

    /// Get commit history for a file asynchronously.
    pub fn file_history_async(
        &self,
        file_path: &Path,
        limit: usize,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<FileHistoryEntry>>> {
        let repo_path = self.repo_path().to_path_buf();
        let file_path = file_path.to_path_buf();
        cx.spawn(async move |_this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .spawn(async move { compute_file_history(&repo_path, &file_path, limit) })
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;
    use std::path::Path;

    // Build a repo where:
    // - "tracked.txt" is created in commit 1, modified in commit 3
    // - "other.txt"   is created in commit 2
    fn make_multi_file_repo() -> TempRepo {
        let repo = TempRepo::init();
        repo.commit_file("tracked.txt", "hello\n", "add tracked.txt");
        repo.commit_file("other.txt", "world\n", "add other.txt");
        repo.commit_file("tracked.txt", "hello updated\n", "modify tracked.txt");
        repo
    }

    #[test]
    fn file_history_returns_only_touching_commits() {
        let repo = make_multi_file_repo();
        let entries = compute_file_history(repo.path(), Path::new("tracked.txt"), 100).unwrap();
        // commit 1 (add) + commit 3 (modify) touch tracked.txt; commit 2 does not
        assert_eq!(entries.len(), 2, "expected 2 commits for tracked.txt");
    }

    #[test]
    fn file_history_unrelated_file_excluded() {
        let repo = make_multi_file_repo();
        let entries = compute_file_history(repo.path(), Path::new("other.txt"), 100).unwrap();
        // Only commit 2 touches other.txt
        assert_eq!(entries.len(), 1, "expected 1 commit for other.txt");
    }

    #[test]
    fn file_history_latest_commit_first() {
        let repo = make_multi_file_repo();
        let entries = compute_file_history(repo.path(), Path::new("tracked.txt"), 100).unwrap();
        // The most recent touching commit is commit 3 ("modify tracked.txt")
        assert!(
            entries[0].commit.summary.contains("modify"),
            "first entry should be the latest modification, got: {:?}",
            entries[0].commit.summary
        );
    }

    #[test]
    fn file_history_at_commit_excludes_later_changes() {
        let repo = make_multi_file_repo();
        let before_latest = repo.repo().revparse_single("HEAD~1").unwrap().id();

        let entries = compute_file_history_at(
            repo.path(),
            Path::new("tracked.txt"),
            100,
            Some(before_latest),
        )
        .unwrap();

        assert_eq!(entries.len(), 1);
        assert!(entries[0].commit.summary.contains("add tracked"));
    }

    #[test]
    fn file_history_limit_respected() {
        let repo = make_multi_file_repo();
        // tracked.txt has 2 touching commits; requesting limit=1 should return 1
        let entries = compute_file_history(repo.path(), Path::new("tracked.txt"), 1).unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn file_history_author_populated() {
        let repo = make_multi_file_repo();
        let entries = compute_file_history(repo.path(), Path::new("tracked.txt"), 100).unwrap();
        assert!(!entries.is_empty());
        assert_eq!(entries[0].commit.author.name, TempRepo::AUTHOR_NAME);
        assert_eq!(entries[0].commit.author.email, TempRepo::AUTHOR_EMAIL);
    }

    #[test]
    fn file_history_short_id_is_seven_chars() {
        let repo = make_multi_file_repo();
        let entries = compute_file_history(repo.path(), Path::new("tracked.txt"), 100).unwrap();
        for entry in &entries {
            assert_eq!(
                entry.commit.short_id.len(),
                7,
                "short_id should be 7 chars, got {:?}",
                entry.commit.short_id
            );
        }
    }

    #[test]
    fn file_history_nonexistent_file_returns_empty() {
        let repo = make_multi_file_repo();
        let entries =
            compute_file_history(repo.path(), Path::new("does_not_exist.txt"), 100).unwrap();
        assert!(entries.is_empty(), "unknown file should yield 0 entries");
    }

    #[test]
    fn file_history_follows_a_rename() {
        let repo = TempRepo::init();
        let body = "a line long enough for git to see the same file\n".repeat(8);
        repo.commit_file("old_name.txt", &body, "add old_name.txt");
        std::fs::rename(
            repo.path().join("old_name.txt"),
            repo.path().join("new_name.txt"),
        )
        .unwrap();
        let mut index = repo.repo().index().unwrap();
        index.remove_path(Path::new("old_name.txt")).unwrap();
        index.add_path(Path::new("new_name.txt")).unwrap();
        index.write().unwrap();
        repo.commit("rename to new_name.txt");

        let entries = compute_file_history(repo.path(), Path::new("new_name.txt"), 100).unwrap();
        let summaries: Vec<&str> = entries
            .iter()
            .map(|entry| entry.commit.summary.as_str())
            .collect();
        assert_eq!(summaries, ["rename to new_name.txt", "add old_name.txt"]);
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_path()).collect();
        assert_eq!(
            paths,
            [Path::new("new_name.txt"), Path::new("old_name.txt")]
        );
    }

    #[test]
    fn file_history_takes_the_name_literally() {
        let repo = TempRepo::init();
        repo.commit_file("[id].tsx", "one\n", "add [id].tsx");
        repo.commit_file("i.tsx", "two\n", "add i.tsx");

        let entries = compute_file_history(repo.path(), Path::new("[id].tsx"), 100).unwrap();
        let summaries: Vec<&str> = entries
            .iter()
            .map(|entry| entry.commit.summary.as_str())
            .collect();
        assert_eq!(summaries, ["add [id].tsx"]);
    }

    #[test]
    fn file_history_err_on_bad_repo() {
        let result = compute_file_history(Path::new("/no/such/repo"), Path::new("file.txt"), 10);
        assert!(result.is_err());
    }
}
