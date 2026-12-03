//! The change an AI prompt describes, one entry per file.
//!
//! A single patch string cannot be filtered: a credentials file staged next to
//! source went to the provider verbatim, and a lockfile early in path order
//! filled the byte budget before any source file was reached. Each file comes
//! out separately here, with its own counts, so the caller can withhold,
//! summarise and share the budget file by file.
//!
//! Everything here is blocking libgit2 work; call it from a background task.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context as _, Result};
use git2::{AttrCheckFlags, AttrValue, Diff, DiffOptions, Oid, Repository, Sort};

/// One file's part of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptFileDiff {
    /// Repository-relative, with forward slashes.
    pub path: String,
    /// `A`, `M`, `D`, `R`, `C` or `T`, as `git status --short` writes it.
    pub status: char,
    /// The unified patch for this file alone, headers included.
    pub patch: String,
    pub additions: usize,
    pub deletions: usize,
    /// Marked `linguist-generated` in `.gitattributes`.
    pub generated: bool,
    /// libgit2 could not render the file as text.
    pub binary: bool,
}

impl PromptFileDiff {
    /// Lines added and removed together.
    pub fn changed_lines(&self) -> usize {
        self.additions + self.deletions
    }
}

/// What the staged change is compared against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptDiffBase {
    /// `HEAD` against the index: the commit about to be made.
    Head,
    /// `HEAD^` against the index: the commit an amend will leave behind, which
    /// is the old commit and the staged fix-up together.
    HeadParent,
}

/// The staged change, per file, against `base`.
///
/// An unborn `HEAD`, or amending a root commit, compares against the empty
/// tree, so the first commit of a repository is described in full.
pub fn compute_prompt_diff(repo_path: &Path, base: PromptDiffBase) -> Result<Vec<PromptFileDiff>> {
    let repo = Repository::open(repo_path)?;
    let head_commit = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
    let base_tree = match base {
        PromptDiffBase::Head => head_commit.and_then(|commit| commit.tree().ok()),
        PromptDiffBase::HeadParent => head_commit
            .and_then(|commit| commit.parent(0).ok())
            .and_then(|parent| parent.tree().ok()),
    };
    let diff = repo.diff_tree_to_index(base_tree.as_ref(), None, Some(&mut prompt_options()))?;
    files_of(&repo, &diff)
}

/// The commits and the change a pull request from `head` into `base` carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RangePrompt {
    /// Full commit messages, oldest first, trimmed.
    pub commit_messages: Vec<String>,
    pub files: Vec<PromptFileDiff>,
}

/// Commits listed for a pull request before the rest are left out.
const MAX_RANGE_COMMITS: usize = 100;

/// What merging `head` into `base` would bring: the commits on `head` since
/// the two diverged, and the diff from their merge base to `head`.
///
/// Each name is resolved as given first, then as `origin/<name>`, so a base
/// branch that exists only on the remote still works.
pub fn compute_range_prompt(repo_path: &Path, base: &str, head: &str) -> Result<RangePrompt> {
    let repo = Repository::open(repo_path)?;
    let base_oid = resolve_commit(&repo, base)?;
    let head_oid = resolve_commit(&repo, head)?;
    let merge_base = repo
        .merge_base(base_oid, head_oid)
        .with_context(|| format!("{base} and {head} share no history"))?;

    let mut walk = repo.revwalk()?;
    walk.push(head_oid)?;
    walk.hide(merge_base)?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE)?;
    let mut commit_messages = Vec::new();
    for oid in walk.take(MAX_RANGE_COMMITS) {
        let commit = repo.find_commit(oid?)?;
        let message = String::from_utf8_lossy(commit.message_bytes())
            .trim()
            .to_string();
        if !message.is_empty() {
            commit_messages.push(message);
        }
    }

    let base_tree = repo.find_commit(merge_base)?.tree()?;
    let head_tree = repo.find_commit(head_oid)?.tree()?;
    let diff = repo.diff_tree_to_tree(
        Some(&base_tree),
        Some(&head_tree),
        Some(&mut prompt_options()),
    )?;
    Ok(RangePrompt {
        commit_messages,
        files: files_of(&repo, &diff)?,
    })
}

/// The subjects of the most recent non-merge commits reachable from `HEAD`,
/// newest first. Empty for an unborn branch.
pub fn recent_commit_subjects(repo_path: &Path, count: usize) -> Result<Vec<String>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let repo = Repository::open(repo_path)?;
    let Some(head) = repo.head().ok().and_then(|head| head.target()) else {
        return Ok(Vec::new());
    };
    let mut walk = repo.revwalk()?;
    walk.push(head)?;
    walk.set_sorting(Sort::TIME)?;
    let mut subjects = Vec::with_capacity(count);
    for oid in walk {
        let commit = repo.find_commit(oid?)?;
        if commit.parent_count() > 1 {
            continue;
        }
        let subject = String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default())
            .trim()
            .to_string();
        if subject.is_empty() {
            continue;
        }
        subjects.push(subject);
        if subjects.len() == count {
            break;
        }
    }
    Ok(subjects)
}

/// Which of `paths` are marked `linguist-generated` in the repository's
/// attributes. Paths are repository-relative; unknown ones are simply absent.
pub fn linguist_generated_paths(repo_path: &Path, paths: &[String]) -> HashSet<String> {
    let Ok(repo) = Repository::open(repo_path) else {
        return HashSet::new();
    };
    paths
        .iter()
        .filter(|path| is_linguist_generated(&repo, path))
        .cloned()
        .collect()
}

fn resolve_commit(repo: &Repository, name: &str) -> Result<Oid> {
    let candidates = [name.to_string(), format!("origin/{name}")];
    candidates
        .iter()
        .find_map(|spec| {
            repo.revparse_single(spec)
                .ok()
                .and_then(|object| object.peel_to_commit().ok())
                .map(|commit| commit.id())
        })
        .with_context(|| format!("No branch or commit named {name}"))
}

fn prompt_options() -> DiffOptions {
    let mut options = DiffOptions::new();
    options.context_lines(3);
    options
}

fn is_linguist_generated(repo: &Repository, path: &str) -> bool {
    let value = repo
        .get_attr_bytes(
            Path::new(path),
            "linguist-generated",
            AttrCheckFlags::INDEX_THEN_FILE,
        )
        .ok()
        .flatten();
    match AttrValue::from_bytes(value) {
        AttrValue::True => true,
        AttrValue::String(text) => matches!(text, "true" | "1" | "yes"),
        _ => false,
    }
}

fn files_of(repo: &Repository, diff: &Diff<'_>) -> Result<Vec<PromptFileDiff>> {
    let mut files = Vec::with_capacity(diff.deltas().len());
    for (index, delta) in diff.deltas().enumerate() {
        let path = delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let generated = is_linguist_generated(repo, &path);
        let patch = git2::Patch::from_diff(diff, index)?;
        let (patch, additions, deletions, binary) = match patch {
            Some(mut patch) => {
                let (_, additions, deletions) = patch.line_stats()?;
                let buf = patch.to_buf()?;
                // Lossy rather than skipped: a Latin-1 source file is better
                // described with a few mangled characters than not at all.
                let text = String::from_utf8_lossy(&buf).into_owned();
                (text, additions, deletions, delta.flags().is_binary())
            }
            None => (String::new(), 0, 0, true),
        };
        let status = match delta.status() {
            git2::Delta::Added | git2::Delta::Untracked => 'A',
            git2::Delta::Deleted => 'D',
            git2::Delta::Renamed => 'R',
            git2::Delta::Copied => 'C',
            git2::Delta::Typechange => 'T',
            _ => 'M',
        };
        files.push(PromptFileDiff {
            path,
            status,
            patch,
            additions,
            deletions,
            generated,
            binary,
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn paths(files: &[PromptFileDiff]) -> Vec<&str> {
        files.iter().map(|file| file.path.as_str()).collect()
    }

    #[test]
    fn each_staged_file_comes_out_separately_with_its_own_counts() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\ntwo\n", "init");
        repo.write_file("a.txt", "one\nTWO\nthree\n");
        repo.stage("a.txt");
        repo.write_file("b.txt", "new\n");
        repo.stage("b.txt");

        let files = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        assert_eq!(paths(&files), vec!["a.txt", "b.txt"]);
        assert_eq!((files[0].additions, files[0].deletions), (2, 1));
        assert_eq!((files[0].status, files[1].status), ('M', 'A'));
        assert!(files[0].patch.contains("+TWO"));
        assert!(!files[0].patch.contains("+new"), "patches must not bleed");
        assert_eq!((files[1].additions, files[1].deletions), (1, 0));
    }

    #[test]
    fn unstaged_edits_are_not_part_of_the_prompt() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        repo.write_file("a.txt", "edited but not staged\n");
        let files = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        assert!(files.is_empty());
    }

    /// Amending with nothing staged rewords the commit; the model has to see
    /// the commit itself, not an empty fix-up delta.
    #[test]
    fn an_amend_describes_the_commit_and_the_fix_up_together() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        repo.commit_file("b.txt", "first draft\n", "add b");
        repo.write_file("c.txt", "fix-up\n");
        repo.stage("c.txt");

        let plain = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        assert_eq!(paths(&plain), vec!["c.txt"]);
        let amend = compute_prompt_diff(repo.path(), PromptDiffBase::HeadParent).unwrap();
        assert_eq!(paths(&amend), vec!["b.txt", "c.txt"]);
    }

    #[test]
    fn amending_a_root_commit_describes_everything_in_it() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        let files = compute_prompt_diff(repo.path(), PromptDiffBase::HeadParent).unwrap();
        assert_eq!(paths(&files), vec!["a.txt"]);
    }

    #[test]
    fn a_first_commit_is_described_against_the_empty_tree() {
        let repo = TempRepo::init();
        repo.write_file("a.txt", "one\n");
        repo.stage("a.txt");
        let files = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        assert_eq!(paths(&files), vec!["a.txt"]);
    }

    #[test]
    fn linguist_generated_files_are_flagged() {
        let repo = TempRepo::init();
        repo.commit_file(".gitattributes", "gen/** linguist-generated\n", "attrs");
        repo.write_file("gen/out.rs", "fn generated() {}\n");
        repo.stage("gen/out.rs");
        repo.write_file("src.rs", "fn main() {}\n");
        repo.stage("src.rs");

        let files = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        let generated: Vec<(&str, bool)> = files
            .iter()
            .map(|file| (file.path.as_str(), file.generated))
            .collect();
        assert_eq!(generated, vec![("gen/out.rs", true), ("src.rs", false)]);
        assert_eq!(
            linguist_generated_paths(repo.path(), &["gen/out.rs".into(), "src.rs".into()]),
            HashSet::from(["gen/out.rs".to_string()])
        );
    }

    #[test]
    fn binary_content_is_flagged_rather_than_dumped() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        repo.write_file_bytes("blob.bin", &[0, 159, 146, 150, 0, 1, 2]);
        repo.stage("blob.bin");
        let files = compute_prompt_diff(repo.path(), PromptDiffBase::Head).unwrap();
        assert!(files[0].binary);
    }

    #[test]
    fn a_range_carries_the_branch_commits_and_its_diff_from_the_merge_base() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        repo.branch("base");
        repo.commit_file("b.txt", "feature\n", "feat: add b\n\nWhy b exists.");
        repo.commit_file("c.txt", "more\n", "feat: add c");

        let range = compute_range_prompt(repo.path(), "base", "HEAD").unwrap();
        assert_eq!(
            range.commit_messages,
            vec![
                "feat: add b\n\nWhy b exists.".to_string(),
                "feat: add c".into()
            ]
        );
        assert_eq!(paths(&range.files), vec!["b.txt", "c.txt"]);
    }

    #[test]
    fn an_unknown_branch_is_an_error_naming_it() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "one\n", "init");
        let error = compute_range_prompt(repo.path(), "nope", "HEAD").unwrap_err();
        assert!(error.to_string().contains("nope"));
    }

    #[test]
    fn recent_subjects_are_newest_first_and_capped() {
        let repo = TempRepo::init();
        repo.commit_file("a.txt", "1\n", "first");
        repo.commit_file("a.txt", "2\n", "second\n\nbody");
        repo.commit_file("a.txt", "3\n", "third");
        assert_eq!(
            recent_commit_subjects(repo.path(), 2).unwrap(),
            vec!["third".to_string(), "second".to_string()]
        );
        assert!(recent_commit_subjects(repo.path(), 0).unwrap().is_empty());
    }

    #[test]
    fn an_unborn_branch_has_no_recent_subjects() {
        let repo = TempRepo::init();
        assert!(recent_commit_subjects(repo.path(), 5).unwrap().is_empty());
    }
}
