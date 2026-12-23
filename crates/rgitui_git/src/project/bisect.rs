//! Bisecting: the operations that drive one, and its log.
//!
//! Each checkout has a bisect of its own, so everything here is asked of a
//! worktree rather than of the project.

use super::checkout::{git_output, git_said};
use super::messages::error;
use super::{GitProject, GitProjectEvent, RefreshData};
use crate::types::GitOperationKind;
use anyhow::Result;
use git2::Repository;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use rgitui_i18n::{msg, Message};
use std::path::Path;

/// A single entry in the bisect log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BisectLogEntry {
    pub decision: BisectDecision,
    /// The commit's full id. Empty for [`BisectDecision::Start`].
    pub sha: String,
    /// The commit subject message (if available).
    pub subject: Option<String>,
}

/// What a line of the bisect log records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BisectDecision {
    Start,
    Good,
    Bad,
    Skip,
    /// The result: the commit that introduced the change.
    FirstBad,
    /// One of the commits the result could be, when only skipped commits are
    /// left to test.
    PossibleFirstBad,
}

/// How a commit is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BisectMark {
    Good,
    Bad,
    Skip,
}

/// The words a bisect was started with for its two answers: `good` and `bad`
/// unless `--term-old` and `--term-new` named others.
struct BisectTerms {
    good: String,
    bad: String,
}

impl BisectTerms {
    /// The terms recorded in `git_dir`, git's own where there are none.
    fn read(git_dir: &Path) -> Self {
        let saved = std::fs::read_to_string(git_dir.join("BISECT_TERMS")).unwrap_or_default();
        let mut lines = saved.lines();
        let mut next = |default: &str| match lines.next() {
            Some(term) if !term.is_empty() => term.to_string(),
            _ => default.to_string(),
        };
        // git writes the bad one first.
        let bad = next("bad");
        let good = next("good");
        Self { good, bad }
    }
}

/// Parse one line of a bisect log. What it records is in comments:
///
/// ```text
/// git bisect start
/// # bad: [def5678] another subject
/// git bisect bad def5678
/// # first bad commit: [def5678] another subject
/// ```
///
/// Newer versions of git put the term of the last one in quotes:
/// `# first 'bad' commit:`.
fn parse_bisect_line(line: &str, terms: &BisectTerms) -> Option<BisectLogEntry> {
    let line = line.trim();
    if line.starts_with("git bisect start") {
        return Some(BisectLogEntry {
            decision: BisectDecision::Start,
            sha: String::new(),
            subject: None,
        });
    }
    let (label, commit) = line.strip_prefix('#')?.trim().split_once(':')?;
    let decision = if label == terms.good {
        BisectDecision::Good
    } else if label == terms.bad {
        BisectDecision::Bad
    } else if label == "skip" {
        BisectDecision::Skip
    } else {
        let term = label.strip_suffix(" commit")?;
        let (decision, term) = match term.strip_prefix("possible first ") {
            Some(term) => (BisectDecision::PossibleFirstBad, term),
            None => (BisectDecision::FirstBad, term.strip_prefix("first ")?),
        };
        let unquoted = term
            .strip_prefix('\'')
            .and_then(|term| term.strip_suffix('\''))
            .unwrap_or(term);
        if unquoted != terms.bad {
            return None;
        }
        decision
    };

    let (sha, subject) = commit.trim().strip_prefix('[')?.split_once(']')?;
    let subject = subject.trim();
    Some(BisectLogEntry {
        decision,
        sha: sha.to_string(),
        subject: (!subject.is_empty()).then(|| subject.to_string()),
    })
}

/// The bisect log in `git_dir`, a checkout's own git directory. Empty when no
/// bisect is in progress there.
fn read_bisect_log(git_dir: &Path) -> Result<Vec<BisectLogEntry>> {
    let log = match std::fs::read(git_dir.join("BISECT_LOG")) {
        Ok(log) => log,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let terms = BisectTerms::read(git_dir);
    Ok(String::from_utf8_lossy(&log)
        .lines()
        .filter_map(|line| parse_bisect_line(line, &terms))
        .collect())
}

/// The log of the bisect in progress in the checkout at `worktree_path`, oldest
/// entry first; empty when there is none.
pub fn compute_bisect_log(worktree_path: &Path) -> Result<Vec<BisectLogEntry>> {
    read_bisect_log(Repository::open(worktree_path)?.path())
}

/// The commit a finished bisect found.
fn first_bad(log: &[BisectLogEntry]) -> Option<&BisectLogEntry> {
    log.last()
        .filter(|entry| entry.decision == BisectDecision::FirstBad)
}

/// The commit the bisect in the checkout `repo` was opened on has found.
pub(super) fn first_bad_commit(repo: &Repository) -> Option<BisectLogEntry> {
    if repo.state() != git2::RepositoryState::Bisect {
        return None;
    }
    let log = read_bisect_log(repo.path()).ok()?;
    first_bad(&log).cloned()
}

/// Where marking a commit left the bisect.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BisectProgress {
    /// There is another commit to test.
    Continues,
    Found(BisectLogEntry),
    /// Only skipped commits are left, so the answer is one of several.
    Exhausted,
}

/// Mark `oid`, or the checked-out commit, in the bisect of `worktree_path`.
fn mark_commit(
    worktree_path: &Path,
    mark: BisectMark,
    oid: Option<git2::Oid>,
) -> Result<BisectProgress> {
    let git_dir = Repository::open(worktree_path)?.path().to_path_buf();
    let terms = BisectTerms::read(&git_dir);
    let term = match mark {
        BisectMark::Good => terms.good,
        BisectMark::Bad => terms.bad,
        BisectMark::Skip => "skip".to_string(),
    };
    let mut args = vec!["bisect".to_string(), term];
    args.extend(oid.map(|oid| oid.to_string()));
    let output = git_output(worktree_path, &args)?;

    let log = read_bisect_log(&git_dir)?;
    // git exits with an error when only skipped commits are left, though the
    // mark was made.
    if log
        .last()
        .is_some_and(|entry| entry.decision == BisectDecision::PossibleFirstBad)
    {
        return Ok(BisectProgress::Exhausted);
    }
    if !output.status.success() {
        return Err(error(Message::verbatim(git_said(&output))));
    }
    Ok(match first_bad(&log) {
        Some(found) => BisectProgress::Found(found.clone()),
        None => BisectProgress::Continues,
    })
}

/// Run `git bisect <args>` in `worktree_path`.
fn run_bisect(worktree_path: &Path, args: &[&str]) -> Result<()> {
    let output = git_output(worktree_path, &[&["bisect"], args].concat())?;
    if !output.status.success() {
        return Err(error(Message::verbatim(git_said(&output))));
    }
    Ok(())
}

/// What a bisect operation is called while it runs and once it is over.
struct BisectSummaries {
    running: Message,
    done: Message,
    failed: Message,
}

impl GitProject {
    /// The log of the bisect in progress in `worktree_path`, read on a
    /// background thread.
    pub fn bisect_log_async_at(
        &self,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<BisectLogEntry>>> {
        let worktree_path = worktree_path.to_path_buf();
        cx.background_executor()
            .spawn(async move { compute_bisect_log(&worktree_path) })
    }

    /// The commit the bisect in `worktree_path` found, once it has found one,
    /// as of the last refresh.
    pub fn first_bad_commit_at(&self, worktree_path: &Path) -> Option<&BisectLogEntry> {
        self.first_bad_commits.get(worktree_path)
    }

    /// Start a bisect in `worktree_path`: a search for the commit that
    /// introduced a bug, driven by [`Self::bisect_mark_at`].
    pub fn bisect_start_at(
        &mut self,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.bisect_operation(
            worktree_path,
            BisectSummaries {
                running: msg!("git.bisect_start.running"),
                done: msg!("git.bisect_start.done"),
                failed: msg!("git.bisect_start.failed"),
            },
            msg!("git.bisect_start.detail"),
            |worktree_path| {
                run_bisect(worktree_path, &["start"])?;
                Ok(BisectProgress::Continues)
            },
            cx,
        )
    }

    /// Mark `oid`, or the commit checked out in `worktree_path` when it is
    /// `None`, in that checkout's bisect.
    pub fn bisect_mark_at(
        &mut self,
        mark: BisectMark,
        oid: Option<git2::Oid>,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let commit = oid
            .map(|oid| format!("{oid:.7}"))
            .unwrap_or_else(|| "HEAD".to_string());
        let (summaries, detail) = match mark {
            BisectMark::Good => (
                BisectSummaries {
                    running: msg!("git.bisect_good.running", commit = &commit),
                    done: msg!("git.bisect_good.done", commit = &commit),
                    failed: msg!("git.bisect_good.failed", commit = &commit),
                },
                msg!("git.bisect.continues_detail"),
            ),
            BisectMark::Bad => (
                BisectSummaries {
                    running: msg!("git.bisect_bad.running", commit = &commit),
                    done: msg!("git.bisect_bad.done", commit = &commit),
                    failed: msg!("git.bisect_bad.failed", commit = &commit),
                },
                msg!("git.bisect.continues_detail"),
            ),
            BisectMark::Skip => (
                BisectSummaries {
                    running: msg!("git.bisect_skip.running", commit = &commit),
                    done: msg!("git.bisect_skip.done", commit = &commit),
                    failed: msg!("git.bisect_skip.failed", commit = &commit),
                },
                msg!("git.bisect_skip.continues_detail"),
            ),
        };
        self.bisect_operation(
            worktree_path,
            summaries,
            detail,
            move |worktree_path| mark_commit(worktree_path, mark, oid),
            cx,
        )
    }

    /// End the bisect in `worktree_path` and return to where it started from.
    pub fn bisect_reset_at(
        &mut self,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.bisect_operation(
            worktree_path,
            BisectSummaries {
                running: msg!("git.bisect_reset.running"),
                done: msg!("git.bisect_reset.done"),
                failed: msg!("git.bisect_reset.failed"),
            },
            msg!("git.bisect_reset.detail"),
            |worktree_path| {
                run_bisect(worktree_path, &["reset"])?;
                Ok(BisectProgress::Continues)
            },
            cx,
        )
    }

    /// Run `work` in `worktree_path` as a bisect operation and report where it
    /// left the bisect. `detail` is what to say while it goes on.
    fn bisect_operation(
        &mut self,
        worktree_path: &Path,
        summaries: BisectSummaries,
        detail: Message,
        work: impl FnOnce(&Path) -> Result<BisectProgress> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        log::info!("{} ({})", summaries.running, worktree_path.display());
        let refresh = self.operation_refresh(worktree_path);
        let branch_name = self.head_branch_at(worktree_path);
        let operation_id = self.begin_operation(
            GitOperationKind::Bisect,
            summaries.running,
            None,
            branch_name.clone(),
            cx,
        );
        self.note_operation_worktree(operation_id, worktree_path);
        let worktree_path = worktree_path.to_path_buf();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result: Result<(BisectProgress, RefreshData)> = cx
                .background_executor()
                .spawn(async move {
                    let progress = work(&worktree_path)?;
                    Ok((progress, refresh.gather()?))
                })
                .await;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    let kind = GitOperationKind::Bisect;
                    let (progress, data) = match result {
                        Ok(done) => done,
                        Err(e) => {
                            this.fail_op_with_error(
                                operation_id,
                                kind,
                                summaries.failed,
                                &e,
                                (None, branch_name, false),
                                cx,
                            );
                            cx.notify();
                            return Err(e);
                        }
                    };
                    this.apply_operation_refresh(data, cx);
                    match progress {
                        BisectProgress::Continues => this.complete_op(
                            operation_id,
                            kind,
                            summaries.done,
                            (Some(detail), None, branch_name),
                            cx,
                        ),
                        BisectProgress::Found(found) => {
                            let commit = format!(
                                "{} {}",
                                &found.sha[..found.sha.len().min(7)],
                                found.subject.unwrap_or_default()
                            );
                            this.complete_op(
                                operation_id,
                                kind,
                                msg!("git.bisect.complete"),
                                (
                                    Some(msg!("git.bisect.found_detail", commit = commit.trim())),
                                    None,
                                    branch_name,
                                ),
                                cx,
                            )
                        }
                        BisectProgress::Exhausted => this.fail_op(
                            operation_id,
                            kind,
                            msg!("git.bisect.exhausted"),
                            msg!("git.bisect.exhausted_detail"),
                            (None, branch_name, false),
                            cx,
                        ),
                    }
                    cx.emit(GitProjectEvent::RepositoryChanged);
                    cx.notify();
                    Ok(())
                })
            })?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn parse(line: &str) -> Option<BisectLogEntry> {
        let terms = BisectTerms {
            good: "good".into(),
            bad: "bad".into(),
        };
        parse_bisect_line(line, &terms)
    }

    #[test]
    fn the_lines_git_writes_are_read() {
        let entry = parse("# bad: [193310c2a4bad2faf55] feat(ui): begin").unwrap();
        assert_eq!(entry.decision, BisectDecision::Bad);
        assert_eq!(entry.sha, "193310c2a4bad2faf55");
        assert_eq!(entry.subject.as_deref(), Some("feat(ui): begin"));

        let entry = parse("# first bad commit: [193310c] feat: x").unwrap();
        assert_eq!(entry.decision, BisectDecision::FirstBad);
        assert_eq!(entry.subject.as_deref(), Some("feat: x"));

        // As git 2.56 writes it.
        let entry = parse("# first 'bad' commit: [193310c] feat: x").unwrap();
        assert_eq!(entry.decision, BisectDecision::FirstBad);
        for line in [
            "# possible first bad commit: [193310c] feat: x",
            "# possible first 'bad' commit: [193310c] feat: x",
        ] {
            let entry = parse(line).unwrap();
            assert_eq!(entry.decision, BisectDecision::PossibleFirstBad);
        }

        let entry = parse("git bisect start 'HEAD' 'v1'").unwrap();
        assert_eq!(entry.decision, BisectDecision::Start);
        assert!(entry.sha.is_empty());
    }

    #[test]
    fn other_lines_are_not_decisions() {
        for line in [
            "",
            "git bisect bad 193310c",
            "# status: waiting for both good and bad commits",
            "# only skipped commits left to test",
            "# old: [193310c] another bisect's word",
            "# first 'new' commit: [193310c] another bisect's word",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
    }

    /// Commits 1 to `count`, each a day after the last.
    fn history(count: usize) -> (TempRepo, Vec<git2::Oid>) {
        let repo = TempRepo::init();
        let commits = (1..=count)
            .map(|n| repo.commit_file("file.txt", &n.to_string(), &format!("commit {n}")))
            .collect();
        (repo, commits)
    }

    fn decisions(path: &Path) -> Vec<BisectDecision> {
        compute_bisect_log(path)
            .unwrap()
            .iter()
            .map(|entry| entry.decision)
            .collect()
    }

    #[test]
    fn a_finished_bisect_names_the_commit() {
        let (repo, commits) = history(3);
        assert!(compute_bisect_log(repo.path()).unwrap().is_empty());
        run_bisect(repo.path(), &["start"]).unwrap();
        assert_eq!(decisions(repo.path()), [BisectDecision::Start]);

        let mark = |mark, oid| mark_commit(repo.path(), mark, oid).unwrap();
        assert_eq!(mark(BisectMark::Bad, None), BisectProgress::Continues);
        assert_eq!(
            mark(BisectMark::Good, Some(commits[0])),
            BisectProgress::Continues
        );
        assert_eq!(first_bad_commit(repo.repo()), None);
        let found = mark(BisectMark::Bad, None);
        let culprit = BisectLogEntry {
            decision: BisectDecision::FirstBad,
            sha: commits[1].to_string(),
            subject: Some("commit 2".into()),
        };
        assert_eq!(found, BisectProgress::Found(culprit.clone()));
        assert_eq!(first_bad_commit(repo.repo()), Some(culprit));

        run_bisect(repo.path(), &["reset"]).unwrap();
        assert_eq!(first_bad_commit(repo.repo()), None);
        assert!(compute_bisect_log(repo.path()).unwrap().is_empty());
    }

    #[test]
    fn a_bisect_with_its_own_terms_is_read_and_driven() {
        let (repo, commits) = history(3);
        run_bisect(
            repo.path(),
            &[
                "start",
                "--term-old=fine",
                "--term-new=broken",
                &commits[2].to_string(),
                &commits[0].to_string(),
            ],
        )
        .unwrap();
        let found = mark_commit(repo.path(), BisectMark::Good, None).unwrap();
        assert!(
            matches!(&found, BisectProgress::Found(entry) if entry.sha == commits[2].to_string()),
            "{found:?}"
        );
        let marks: Vec<_> = decisions(repo.path())
            .into_iter()
            .filter(|decision| *decision != BisectDecision::Start)
            .collect();
        assert_eq!(
            marks,
            [
                BisectDecision::Bad,
                BisectDecision::Good,
                BisectDecision::Good,
                BisectDecision::FirstBad
            ]
        );
    }

    #[test]
    fn running_out_of_commits_to_test_is_not_a_failed_mark() {
        let (repo, commits) = history(3);
        run_bisect(repo.path(), &["start"]).unwrap();
        mark_commit(repo.path(), BisectMark::Bad, None).unwrap();
        mark_commit(repo.path(), BisectMark::Good, Some(commits[0])).unwrap();
        assert_eq!(
            mark_commit(repo.path(), BisectMark::Skip, None).unwrap(),
            BisectProgress::Exhausted
        );
        assert_eq!(first_bad_commit(repo.repo()), None);
    }

    #[test]
    fn marking_without_a_bisect_fails_with_what_git_says() {
        let (repo, _) = history(1);
        let error = mark_commit(repo.path(), BisectMark::Good, None).unwrap_err();
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn each_worktree_has_its_own_bisect() {
        let (repo, commits) = history(3);
        let dir = tempfile::TempDir::new().unwrap();
        let linked = dir.path().join("linked");
        super::super::git_command()
            .current_dir(repo.path())
            .args(["worktree", "add", "--detach"])
            .arg(&linked)
            .output()
            .unwrap();

        run_bisect(&linked, &["start"]).unwrap();
        mark_commit(&linked, BisectMark::Bad, None).unwrap();
        mark_commit(&linked, BisectMark::Good, Some(commits[0])).unwrap();
        mark_commit(&linked, BisectMark::Good, None).unwrap();

        let found = first_bad_commit(&Repository::open(&linked).unwrap());
        assert_eq!(found.map(|entry| entry.sha), Some(commits[2].to_string()));
        assert!(compute_bisect_log(repo.path()).unwrap().is_empty());
        assert_eq!(repo.head_oid(), commits[2], "the main checkout stayed put");
    }
}
