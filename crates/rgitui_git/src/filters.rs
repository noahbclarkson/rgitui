//! Files git converts in ways libgit2 does not: external clean and smudge
//! filters, which is how Git LFS works, and `working-tree-encoding`.
//!
//! libgit2 runs no external filter, so it would store such a file exactly as
//! it is on disk (with LFS, the whole asset instead of its pointer), write the
//! stored form back to disk, and, whenever it has to compare contents, report
//! a file as changed that `git status` says nothing about. Writing one of
//! these files goes through git's own plumbing instead ([`stage`],
//! [`restore_from_index`]), and status readers take the false changes out with
//! [`unchanged_paths`].

use std::collections::{HashMap, HashSet};
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use git2::{AttrCheckFlags, AttrValue, Oid, Repository, Status, Statuses};

/// Whether git converts `path` between the working tree and the index in a way
/// libgit2 cannot, so that git itself has to stage and restore it.
pub(crate) fn needs_git(repo: &Repository, path: &Path) -> bool {
    let attribute = |name| {
        let value = repo
            .get_attr(path, name, AttrCheckFlags::FILE_THEN_INDEX)
            .unwrap_or(None);
        match AttrValue::from_string(value) {
            AttrValue::String(value) => Some(value.to_owned()),
            _ => None,
        }
    };
    if attribute("filter").is_some_and(|driver| has_commands(repo, &driver)) {
        return true;
    }
    attribute("working-tree-encoding").is_some_and(|encoding| {
        !encoding.eq_ignore_ascii_case("utf-8") && !encoding.eq_ignore_ascii_case("utf8")
    })
}

/// Whether the filter called `driver` is configured to run anything. git
/// ignores a `filter` attribute that names one that is not.
fn has_commands(repo: &Repository, driver: &str) -> bool {
    repo.config().is_ok_and(|config| {
        ["clean", "smudge", "process"].iter().any(|command| {
            config
                .get_entry(&format!("filter.{driver}.{command}"))
                .is_ok()
        })
    })
}

/// Stage `paths` as they are on disk, a missing one as deleted.
pub(crate) fn stage<P: AsRef<Path>>(repo: &Repository, paths: &[P]) -> Result<()> {
    // Takes file names, not pathspecs, and unlike `git add` runs no hook and
    // does not refuse ignored files.
    run_on_paths(
        repo,
        &[
            "update-index",
            "--add",
            "--remove",
            "--replace",
            "-z",
            "--stdin",
        ],
        paths,
    )
}

/// Write the staged version of `paths` over what is on disk.
pub(crate) fn restore_from_index<P: AsRef<Path>>(repo: &Repository, paths: &[P]) -> Result<()> {
    // Takes file names, not pathspecs, and unlike `git checkout -- <path>`
    // does not run the post-checkout hook.
    run_on_paths(
        repo,
        &["checkout-index", "--force", "--index", "-z", "--stdin"],
        paths,
    )
}

/// Run git with `args` at the root of `repo`'s working tree, with `paths` on
/// its standard input, separated by NULs.
fn run_on_paths<P: AsRef<Path>>(repo: &Repository, args: &[&str], paths: &[P]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let workdir = repo
        .workdir()
        .context("This is a bare repository, so it has no working tree.")?;
    // A file rather than a pipe: git may fill its error pipe while this
    // process is still writing.
    let mut input = tempfile::tempfile().context("Failed to prepare the paths for git")?;
    for path in paths {
        input.write_all(&git_path(path.as_ref()))?;
        input.write_all(&[0])?;
    }
    input.rewind()?;
    let output = crate::git_command()
        .current_dir(workdir)
        .args(args)
        .stdin(Stdio::from(input))
        .output()
        .with_context(|| format!("Failed to run git {}", args[0]))?;
    if !output.status.success() {
        anyhow::bail!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// `path` the way git spells it: with forward slashes.
pub(crate) fn git_path(path: &Path) -> Vec<u8> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if cfg!(windows) {
        bytes
            .iter()
            .map(|byte| if *byte == b'\\' { b'/' } else { *byte })
            .collect()
    } else {
        bytes.to_vec()
    }
}

/// What git's answer about one file depends on: the file on disk and the blob
/// it is compared with.
#[derive(Clone, PartialEq, Eq)]
struct Compared {
    len: u64,
    modified: SystemTime,
    staged: Oid,
}

/// git's answers to "does this file differ from the index?", by absolute path.
/// Asking means a git process that may run a filter over a large file, so it
/// happens once per version of a file rather than on every refresh.
static ANSWERS: parking_lot::Mutex<Option<HashMap<PathBuf, (Compared, bool)>>> =
    parking_lot::Mutex::new(None);

/// Answers kept before the table is emptied, so it cannot grow without end.
const MAX_ANSWERS: usize = 10_000;

/// How old a file has to be for git's answer about it to be kept. A second
/// edit inside one tick of the filesystem's clock could otherwise go unseen.
const SETTLED: Duration = Duration::from_secs(2);

/// The paths `statuses` reports as modified in the working tree that git, with
/// its filters applied, finds unchanged. Runs git only when a file that needs
/// it was not asked about before in its present state.
pub(crate) fn unchanged_paths(repo: &Repository, statuses: &Statuses<'_>) -> HashSet<String> {
    let Some(workdir) = repo.workdir() else {
        return HashSet::new();
    };
    let candidates: Vec<(String, PathBuf, Compared)> = statuses
        .iter()
        .filter(|entry| entry.status().contains(Status::WT_MODIFIED))
        .filter_map(|entry| {
            let path = entry.path().ok()?;
            let staged = entry.index_to_workdir()?.old_file().id();
            if !needs_git(repo, Path::new(path)) {
                return None;
            }
            let absolute = workdir.join(path);
            let metadata = std::fs::symlink_metadata(&absolute).ok()?;
            let compared = Compared {
                len: metadata.len(),
                modified: metadata.modified().ok()?,
                staged,
            };
            Some((path.to_owned(), absolute, compared))
        })
        .collect();
    if candidates.is_empty() {
        return HashSet::new();
    }

    let mut unchanged = HashSet::new();
    let mut unknown = Vec::new();
    {
        let answers = ANSWERS.lock();
        for candidate in candidates {
            match answers.as_ref().and_then(|known| known.get(&candidate.1)) {
                Some((compared, same)) if *compared == candidate.2 => {
                    if *same {
                        unchanged.insert(candidate.0);
                    }
                }
                _ => unknown.push(candidate),
            }
        }
    }
    if unknown.is_empty() {
        return unchanged;
    }

    let changed = match changed_paths(workdir) {
        Ok(changed) => changed,
        Err(error) => {
            log::warn!("Could not check filtered files with git status: {error:#}");
            return unchanged;
        }
    };
    let now = SystemTime::now();
    let mut answers = ANSWERS.lock();
    let answers = answers.get_or_insert_default();
    if answers.len() + unknown.len() > MAX_ANSWERS {
        answers.clear();
    }
    for (path, absolute, compared) in unknown {
        let same = !changed.contains(path.as_bytes());
        if now
            .duration_since(compared.modified)
            .is_ok_and(|age| age > SETTLED)
        {
            answers.insert(absolute, (compared, same));
        }
        if same {
            unchanged.insert(path);
        }
    }
    unchanged
}

/// The tracked files git finds changed in the working tree.
fn changed_paths(workdir: &Path) -> Result<HashSet<Vec<u8>>> {
    let output = crate::git_command()
        // Not to write the index from a status read.
        .arg("--no-optional-locks")
        .args(["status", "--porcelain=v1", "-z", "--no-renames"])
        .args(["--untracked-files=no", "--ignore-submodules=all"])
        .current_dir(workdir)
        .stdin(Stdio::null())
        .output()
        .context("Failed to run git status")?;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        // Two status letters and a space, then the path. The second letter is
        // the working tree's.
        .filter(|record| record.len() > 3 && record[1] != b' ')
        .map(|record| record[3..].to_vec())
        .collect())
}

#[cfg(test)]
pub(crate) mod test_support {
    use rgitui_test_support::TempRepo;

    use crate::sparse::test_support::git;

    /// A repository whose `*.up` files are stored in capitals and written to
    /// disk in small letters, with `.gitattributes` committed. The same
    /// mechanism Git LFS uses.
    pub(crate) fn filtered_repo() -> TempRepo {
        let repo = TempRepo::init();
        git(repo.path(), &["config", "filter.up.clean", "tr a-z A-Z"]);
        git(repo.path(), &["config", "filter.up.smudge", "tr A-Z a-z"]);
        repo.commit_file(".gitattributes", "*.up filter=up\n", "attributes");
        repo
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::filtered_repo;
    use super::*;
    use crate::sparse::test_support::{git, porcelain};
    use rgitui_test_support::TempRepo;

    #[test]
    fn a_file_needs_git_only_when_its_filter_runs_something() {
        let repo = filtered_repo();
        repo.write_file(
            ".gitattributes",
            "*.up filter=up\n*.none filter=missing\n*.off -filter\n*.wide working-tree-encoding=UTF-16LE\n*.plain working-tree-encoding=UTF-8\n",
        );
        for (path, expected) in [
            ("a.up", true),
            ("dir/a.up", true),
            ("a.none", false),
            ("a.off", false),
            ("a.wide", true),
            ("a.plain", false),
            ("a.txt", false),
        ] {
            assert_eq!(needs_git(repo.repo(), Path::new(path)), expected, "{path}");
        }
    }

    #[test]
    fn a_filtered_file_git_finds_unchanged_is_not_reported() {
        let repo = filtered_repo();
        repo.write_file("a.up", "hello\n");
        repo.write_file("b.up", "hello\n");
        stage(repo.repo(), &["a.up", "b.up"]).unwrap();
        // New timestamps make libgit2 compare contents, and it cannot see
        // through the filter.
        let later = SystemTime::now() + Duration::from_secs(5);
        for name in ["a.up", "b.up"] {
            std::fs::File::options()
                .write(true)
                .open(repo.path().join(name))
                .unwrap()
                .set_modified(later)
                .unwrap();
        }
        repo.write_file("b.up", "changed\n");

        let git2_repo = Repository::open(repo.path()).unwrap();
        let statuses = git2_repo.statuses(None).unwrap();
        assert!(statuses.iter().any(
            |entry| entry.path() == Ok("a.up") && entry.status().contains(Status::WT_MODIFIED)
        ));
        assert_eq!(
            unchanged_paths(&git2_repo, &statuses),
            HashSet::from(["a.up".to_string()])
        );
    }

    #[test]
    fn an_answer_is_reused_until_the_file_changes() {
        let repo = filtered_repo();
        let set_age = |seconds| {
            std::fs::File::options()
                .write(true)
                .open(repo.path().join("a.up"))
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(seconds))
                .unwrap();
        };
        let unchanged = || {
            let git2_repo = Repository::open(repo.path()).unwrap();
            let statuses = git2_repo.statuses(None).unwrap();
            unchanged_paths(&git2_repo, &statuses)
        };
        repo.write_file("a.up", "hello\n");
        stage(repo.repo(), &["a.up"]).unwrap();
        set_age(100);
        assert_eq!(unchanged(), HashSet::from(["a.up".to_string()]));
        let key = Repository::open(repo.path())
            .unwrap()
            .workdir()
            .unwrap()
            .join("a.up");
        assert!(ANSWERS
            .lock()
            .as_ref()
            .is_some_and(|known| known.get(&key).is_some_and(|(_, same)| *same)));

        repo.write_file("a.up", "other\n");
        set_age(50);
        assert!(unchanged().is_empty());
    }

    #[test]
    fn staging_and_restoring_apply_the_filters_and_take_names_literally() {
        let repo = filtered_repo();
        for name in ["[i].up", "i.up"] {
            repo.write_file(name, "one\n");
        }
        stage(repo.repo(), &["[i].up", "i.up"]).unwrap();
        assert_eq!(git(repo.path(), &["show", ":[i].up"]), "ONE\n");

        for name in ["[i].up", "i.up"] {
            repo.write_file(name, "two\n");
        }
        stage(repo.repo(), &["[i].up"]).unwrap();
        assert_eq!(git(repo.path(), &["show", ":[i].up"]), "TWO\n");
        assert_eq!(git(repo.path(), &["show", ":i.up"]), "ONE\n");

        repo.write_file("[i].up", "three\n");
        restore_from_index(repo.repo(), &["[i].up"]).unwrap();
        let read = |name| std::fs::read_to_string(repo.path().join(name)).unwrap();
        assert_eq!(read("[i].up"), "two\n");
        assert_eq!(read("i.up"), "two\n");
        assert_eq!(porcelain(repo.path()), "A  [i].up\nAM i.up\n");
    }

    #[test]
    fn git_s_reason_is_kept_when_it_refuses() {
        let repo = TempRepo::with_commits(1);
        let error = restore_from_index(repo.repo(), &["missing.txt"]).unwrap_err();
        assert!(error.to_string().contains("missing.txt"), "{error}");
    }
}
