use super::messages::error;
use anyhow::{Context as _, Result};
use git2::Repository;
use gpui::{AsyncApp, Context, Task, WeakEntity};
use rgitui_i18n::{msg, msgp, Message};
use std::path::Path;

use crate::types::*;

use super::argsafe::sh_quote;
use super::autostash::AutostashRestore;
use super::ensure_clean_worktree;
use super::failure::{failure, OperationFailure};
use super::sequencer::run_abort;
use super::{GitProject, GitProjectEvent, RefreshData};

/// Where a rebase's reword messages wait, inside git's own state directory for
/// the rebase, so git deletes them with it when the rebase ends or is aborted.
const MESSAGES_DIR: &str = "rebase-merge/rgitui";

/// How a rebase that git started ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RebaseOutcome {
    Finished,
    /// Stopped on a commit that conflicts.
    Conflicts(String),
    /// Stopped part-way for another reason, such as a hook refusing a
    /// reworded message. Continuing tries the same step again.
    Stopped(String),
}

/// Whether the plan's squashes have something to go into: git melds each into
/// the commit before it, so the oldest commit that is kept cannot be one.
/// `actions` run newest first, as a plan's entries do.
fn squashes_have_a_target<'a>(
    actions: impl DoubleEndedIterator<Item = &'a RebaseEntryAction>,
) -> bool {
    !matches!(
        actions
            .rev()
            .find(|action| !matches!(action, RebaseEntryAction::Drop)),
        Some(RebaseEntryAction::Squash | RebaseEntryAction::Fixup)
    )
}

/// `message` with its subject — everything before the first blank line —
/// replaced by `subject` and the body and trailers kept. `None` when that
/// changes nothing.
fn with_subject(message: &str, subject: &str) -> Option<String> {
    let subject = subject.trim();
    let message = message.trim_start_matches(['\n', '\r']);
    let mut end = 0;
    for line in message.split_inclusive('\n') {
        if line.trim().is_empty() {
            break;
        }
        end += line.len();
    }
    let old = message[..end]
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    if subject.is_empty() || subject == old {
        return None;
    }
    let body = &message[end..];
    Some(format!("{subject}\n{body}"))
}

/// The commit the plan is replayed onto: the parent of the oldest commit it
/// covers. Fails unless the plan covers exactly HEAD's contiguous first-parent
/// range `base..HEAD`.
///
/// The range is derived from HEAD itself, not from the date-ordered `--all`
/// commit list the plan was built from, so a stale or cross-branch plan can't
/// drop, duplicate, or replay commits from an unrelated branch. Reordering
/// within the range is allowed.
fn plan_base(repo: &Repository, entries: &[RebasePlanEntry]) -> Result<git2::Oid> {
    let mut walk = repo.head()?.peel_to_commit()?;
    let mut range = std::collections::HashSet::with_capacity(entries.len());
    for _ in 0..entries.len() {
        range.insert(walk.id());
        walk = walk
            .parent(0)
            .context("rebase range extends past the root commit")?;
    }
    let plan: std::collections::HashSet<git2::Oid> = entries
        .iter()
        .map(|entry| git2::Oid::from_str(&entry.oid))
        .collect::<std::result::Result<_, _>>()?;
    if plan != range {
        return Err(error(msgp!(
            "git.error.rebase_plan_mismatch",
            entries.len()
        )));
    }
    Ok(walk.id())
}

/// Write the plan's todo list and reword messages into `dir`.
///
/// A new message is applied with `exec git commit --amend --file`: git runs
/// `exec` lines through the shell, so the message must never appear on one.
fn write_plan(repo: &Repository, entries: &[RebasePlanEntry], dir: &Path) -> Result<()> {
    let mut todo = String::new();
    for (index, entry) in entries.iter().rev().enumerate() {
        let command = match &entry.action {
            RebaseEntryAction::Pick
            | RebaseEntryAction::Reword(_)
            | RebaseEntryAction::RewordMessage(_) => "pick",
            RebaseEntryAction::Squash => "squash",
            RebaseEntryAction::Fixup => "fixup",
            RebaseEntryAction::Drop => "drop",
        };
        // The subject is there for git's messages; only the id is read.
        let subject = entry.message.lines().next().unwrap_or_default();
        todo.push_str(&format!("{command} {} {subject}\n", entry.oid));

        let commit = repo.find_commit(git2::Oid::from_str(&entry.oid)?)?;
        let original = String::from_utf8_lossy(commit.message_raw_bytes());
        let message = match &entry.action {
            RebaseEntryAction::Reword(subject) => with_subject(&original, subject),
            RebaseEntryAction::RewordMessage(message) => {
                let message = message.trim_end();
                if message.trim().is_empty() || message == original.trim_end() {
                    None
                } else {
                    Some(format!("{message}\n"))
                }
            }
            _ => continue,
        };
        let Some(message) = message else {
            continue;
        };
        let name = format!("reword-{index}");
        std::fs::write(dir.join(&name), message)
            .with_context(|| format!("Failed to write the new message for {}", entry.oid))?;
        todo.push_str(&format!(
            "exec git commit --amend --cleanup=whitespace \
             --file=\"$(git rev-parse --git-path {MESSAGES_DIR})/{name}\"\n"
        ));
    }
    std::fs::write(dir.join("todo"), todo).context("Failed to write the rebase plan")
}

/// A sequence editor that puts the plan written in `dir` in place of the todo
/// list git made. Git runs it through `sh`, on Windows the one it comes with.
fn plan_editor(dir: &Path) -> String {
    // `sh` reads forward slashes on Windows too, and a backslash as an escape.
    let dir = dir.to_string_lossy().into_owned();
    let dir = if cfg!(windows) {
        dir.replace('\\', "/")
    } else {
        dir
    };
    format!(
        "f() {{ cp -R {} \"$(dirname \"$1\")/rgitui\" && cp {} \"$1\"; }}; f",
        sh_quote(&dir),
        sh_quote(&format!("{dir}/todo"))
    )
}

/// What git printed, without its progress lines and its advice to run git
/// commands by hand.
fn essential_output(output: &str) -> String {
    output
        .lines()
        .map(|line| line.rsplit('\r').next().unwrap_or_default().trim_end())
        .filter(|line| {
            !line.is_empty() && !line.starts_with("hint:") && !line.starts_with("Rebasing (")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The line of git's output that names the commit it stopped at.
fn stopped_commit(output: &str) -> &str {
    output
        .lines()
        .find(|line| line.starts_with("Could not apply"))
        .or_else(|| output.lines().next())
        .unwrap_or_default()
}

fn stopped_on_conflict(output: &str) -> bool {
    output.contains("CONFLICT") || output.contains("could not apply")
}

/// Rebase the checkout at `worktree_path` as `entries`, newest first, say.
fn run_rebase_plan(worktree_path: &Path, entries: &[RebasePlanEntry]) -> Result<RebaseOutcome> {
    if entries.is_empty() {
        return Err(error(msg!("git.error.no_rebase_entries")));
    }
    if !squashes_have_a_target(entries.iter().map(|entry| &entry.action)) {
        return Err(error(msg!("git.error.rebase_nothing_to_squash_into")));
    }

    let scratch = tempfile::Builder::new()
        .prefix("rgitui-rebase-")
        .tempdir()
        .context("Failed to create a temporary directory for the rebase plan")?;
    let base = {
        let repo = Repository::open(worktree_path)?;
        ensure_clean_worktree(&repo, msg!("git.operation.interactive_rebase"))?;
        let base = plan_base(&repo, entries)?;
        write_plan(&repo, entries, scratch.path())?;
        base
    };

    let output = super::git_command()
        .current_dir(worktree_path)
        .env("GIT_SEQUENCE_EDITOR", plan_editor(scratch.path()))
        .env("GIT_EDITOR", "true")
        // A reword a hook refuses is tried again on Continue instead of being
        // dropped.
        .args(["rebase", "-i", "--reschedule-failed-exec"])
        .arg(base.to_string())
        .output()
        .context("Failed to execute git rebase -i")?;
    if output.status.success() {
        return Ok(RebaseOutcome::Finished);
    }

    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr).trim(),
        String::from_utf8_lossy(&output.stdout).trim()
    );
    let text = essential_output(&output);
    let repo = Repository::open(worktree_path)?;
    let in_progress =
        RepoState::from_git2(repo.state()).operation_kind() == GitOperationKind::Rebase;
    if in_progress && (repo.index()?.has_conflicts() || stopped_on_conflict(&output)) {
        return Ok(RebaseOutcome::Conflicts(text));
    }
    if in_progress && repo.head()?.target() != Some(base) {
        return Ok(RebaseOutcome::Stopped(text));
    }
    if in_progress {
        // Git could not take the first step, so Continue could not either.
        // Nothing has been rewritten; put the branch back.
        drop(repo);
        run_abort(worktree_path, "rebase")?;
    }
    anyhow::bail!("{text}")
}

/// Leave out the commit the operation stopped in `worktree_path` is at, and
/// carry on with the rest. Returns how reapplying what git had stashed before
/// the operation went, as continuing one does.
fn skip_in_progress_operation(worktree_path: &Path) -> Result<Option<AutostashRestore>> {
    let state = RepoState::from_git2(Repository::open(worktree_path)?.state());
    let Some(subcommand) = state.skip_subcommand() else {
        return Err(error(msg!(
            "git.error.nothing_to_skip",
            operation = state.operation()
        )));
    };
    let output = super::git_command()
        .current_dir(worktree_path)
        .args([subcommand, "--skip"])
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("Failed to execute git {subcommand} --skip"))?;
    let conflicted = Repository::open(worktree_path)?.index()?.has_conflicts();
    if output.status.success() {
        // As after `--continue`: the operation is over, so what conflicts is
        // the changes git put back.
        return Ok(conflicted.then_some(AutostashRestore::Conflicted));
    }
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr).trim(),
        String::from_utf8_lossy(&output.stdout).trim()
    );
    if conflicted && stopped_on_conflict(&output) {
        return Err(failure(
            OperationFailure::StoppedOnConflict,
            msg!("git.skip.next_conflicts"),
        ));
    }
    anyhow::bail!("{}", essential_output(&output))
}

impl GitProject {
    /// Rebase the checkout at `worktree_path` interactively with a prepared
    /// plan, newest commit first.
    ///
    /// Runs `git rebase -i` with a sequence editor that replaces git's todo
    /// list with the plan. A reword replaces the commit's subject and keeps
    /// the rest of its message.
    pub fn rebase_interactive_at(
        &mut self,
        entries: Vec<RebasePlanEntry>,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        log::info!(
            "rebase_interactive: {} commits worktree={}",
            entries.len(),
            worktree_path.display()
        );
        let worktree_path = worktree_path.to_path_buf();
        let refresh = self.operation_refresh(&worktree_path);
        let branch_name = self.head_branch_at(&worktree_path);
        let entry_count = entries.len();
        let operation_id = self.begin_operation(
            GitOperationKind::Rebase,
            msgp!("git.rebase.running", entry_count),
            None,
            branch_name.clone(),
            cx,
        );
        self.note_operation_worktree(operation_id, &worktree_path);

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result: Result<(RebaseOutcome, RefreshData)> = cx
                .background_executor()
                .spawn(async move {
                    let outcome = run_rebase_plan(&worktree_path, &entries)?;
                    Ok((outcome, refresh.gather()?))
                })
                .await;

            cx.update(|cx| {
                this.update(cx, |this, cx| {
                    let stopped = match result {
                        Ok((outcome, data)) => {
                            this.apply_operation_refresh(data, cx);
                            cx.emit(GitProjectEvent::RepositoryChanged);
                            match outcome {
                                RebaseOutcome::Finished => None,
                                RebaseOutcome::Conflicts(output) => {
                                    let detail = stopped_commit(&output);
                                    Some((
                                        msg!("git.rebase.paused"),
                                        failure(
                                            OperationFailure::StoppedOnConflict,
                                            msg!("git.rebase.paused_detail", detail = detail),
                                        ),
                                    ))
                                }
                                RebaseOutcome::Stopped(output) => Some((
                                    msg!("git.rebase.stopped"),
                                    error(Message::verbatim(output)),
                                )),
                            }
                        }
                        Err(e) => {
                            log::error!("Rebase failed: {e}");
                            Some((msg!("git.rebase.failed"), e))
                        }
                    };
                    cx.notify();
                    let Some((summary, e)) = stopped else {
                        this.complete_op(
                            operation_id,
                            GitOperationKind::Rebase,
                            msgp!("git.rebase.done", entry_count),
                            (None, None, branch_name.clone()),
                            cx,
                        );
                        return Ok(());
                    };
                    this.fail_op_with_error(
                        operation_id,
                        GitOperationKind::Rebase,
                        summary,
                        &e,
                        (None, branch_name.clone(), false),
                        cx,
                    );
                    Err(e)
                })
            })?
        })
    }

    /// Leave out the commit that the rebase, cherry-pick or revert paused in
    /// `worktree_path` stopped at, and carry on with the rest.
    pub fn skip_operation_at(
        &mut self,
        worktree_path: &Path,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let state = self.repo_state_at(worktree_path);
        log::info!(
            "skip_operation: state={} worktree={}",
            state.label(),
            worktree_path.display()
        );
        let worktree_path = worktree_path.to_path_buf();
        let refresh = self.operation_refresh(&worktree_path);
        let branch_name = self.head_branch_at(&worktree_path);
        let kind = state.operation_kind();
        let operation = state.operation();
        let operation_id = self.begin_operation(
            kind,
            msg!("git.skip.running", operation = &operation),
            None,
            branch_name.clone(),
            cx,
        );
        self.note_operation_worktree(operation_id, &worktree_path);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (result, data) = cx
                .background_executor()
                .spawn(async move {
                    // Skipping moves HEAD on even when the next commit stops
                    // it again, so the refresh is wanted either way.
                    let result = skip_in_progress_operation(&worktree_path);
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
                        Err(e) => log::error!("refresh after skipping failed: {e}"),
                    }
                    cx.notify();
                    match result {
                        Ok(autostash) => {
                            this.complete_op(
                                operation_id,
                                kind,
                                msg!("git.skip.done", operation = &operation),
                                (None, None, branch_name.clone()),
                                cx,
                            );
                            if let Some(restore) = autostash {
                                this.report_autostash_restore(restore, branch_name.clone(), cx);
                            }
                            Ok(())
                        }
                        Err(e) => {
                            this.fail_op_with_error(
                                operation_id,
                                kind,
                                msg!("git.skip.failed", operation = &operation),
                                &e,
                                (None, branch_name.clone(), false),
                                cx,
                            );
                            Err(e)
                        }
                    }
                })
            })?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    fn git(repo: &TempRepo, args: &[&str]) -> String {
        let output = super::super::git_command()
            .current_dir(repo.path())
            .args(args)
            .output()
            .expect("failed to run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Commits `base`, then one per entry of `messages`, each adding a file of
    /// its own.
    fn history(messages: &[&str]) -> TempRepo {
        let repo = TempRepo::init();
        for (key, value) in [("commit.gpgSign", "false"), ("rebase.autoStash", "false")] {
            repo.repo().config().unwrap().set_str(key, value).unwrap();
        }
        repo.commit_file("base.txt", "base\n", "base");
        for (index, message) in messages.iter().enumerate() {
            repo.commit_file(format!("{index}.txt"), "x\n", message);
        }
        repo
    }

    /// The plan for the newest commits, one per action, newest first.
    fn plan(repo: &TempRepo, actions: Vec<RebaseEntryAction>) -> Vec<RebasePlanEntry> {
        let mut commit = repo.repo().find_commit(repo.head_oid()).unwrap();
        let mut entries = Vec::new();
        for action in actions {
            entries.push(RebasePlanEntry {
                oid: commit.id().to_string(),
                message: commit.summary().unwrap().unwrap().to_string(),
                action,
            });
            commit = commit.parent(0).unwrap();
        }
        entries
    }

    fn state(repo: &TempRepo) -> git2::RepositoryState {
        Repository::open(repo.path()).unwrap().state()
    }

    fn subjects(repo: &TempRepo) -> Vec<String> {
        git(repo, &["log", "--format=%s"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn reword(subject: &str) -> RebaseEntryAction {
        RebaseEntryAction::Reword(subject.into())
    }

    #[test]
    fn a_new_subject_keeps_the_body_and_trailers() {
        assert_eq!(
            with_subject("old\n\nbody\n\nChange-Id: I1\n", "new").as_deref(),
            Some("new\n\nbody\n\nChange-Id: I1\n")
        );
        assert_eq!(with_subject("old\n", "new").as_deref(), Some("new\n"));
        assert_eq!(with_subject("old", "new").as_deref(), Some("new\n"));
        // Git's subject runs to the first blank line.
        assert_eq!(
            with_subject("old\nwrapped\n\nbody\n", "new").as_deref(),
            Some("new\n\nbody\n")
        );
    }

    #[test]
    fn a_subject_left_as_it_was_changes_nothing() {
        assert_eq!(with_subject("old\n\nbody\n", "old"), None);
        assert_eq!(with_subject("old\nwrapped\n\nbody\n", "old wrapped"), None);
        assert_eq!(with_subject("old\n\nbody\n", "  "), None);
    }

    #[test]
    fn rewording_keeps_the_body_and_trailers_of_every_commit() {
        let repo = history(&[
            "one\n\nWhy one.\n\nChange-Id: I111\n",
            "two\n\n# not a comment\n\nCo-authored-by: A <a@example.com>\n",
            "three\n\nWhy three.\n",
        ]);
        let unchanged = repo.head_oid();

        let outcome = run_rebase_plan(
            repo.path(),
            &plan(
                &repo,
                vec![reword("three"), reword("2nd `$(id)`"), reword("1st")],
            ),
        )
        .unwrap();

        assert_eq!(outcome, RebaseOutcome::Finished);
        assert_ne!(repo.head_oid(), unchanged);
        let messages: Vec<String> = (0..3)
            .map(|n| git(&repo, &["log", "-1", "--format=%B", &format!("HEAD~{n}")]))
            .collect();
        assert_eq!(messages[0], "three\n\nWhy three.");
        assert_eq!(
            messages[1],
            "2nd `$(id)`\n\n# not a comment\n\nCo-authored-by: A <a@example.com>"
        );
        assert_eq!(messages[2], "1st\n\nWhy one.\n\nChange-Id: I111");
    }

    #[test]
    fn a_full_message_reword_replaces_the_subject_body_and_trailers() {
        let repo = history(&["one\n\nold body\n\nChange-Id: I1\n", "two"]);
        let unchanged = repo.head_oid();
        let plan = plan(
            &repo,
            vec![
                RebaseEntryAction::Pick,
                RebaseEntryAction::RewordMessage(
                    "one reworded\n\nnew body\n\nChange-Id: I2".into(),
                ),
            ],
        );

        let outcome = run_rebase_plan(repo.path(), &plan).unwrap();

        assert_eq!(outcome, RebaseOutcome::Finished);
        assert_ne!(repo.head_oid(), unchanged);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B", "HEAD~1"]),
            "one reworded\n\nnew body\n\nChange-Id: I2"
        );
        assert_eq!(git(&repo, &["log", "-1", "--format=%s", "HEAD"]), "two");
    }

    #[test]
    fn a_reword_left_as_it_was_rewrites_nothing() {
        let repo = history(&["one\n\nbody\n", "two"]);
        let head = repo.head_oid();
        run_rebase_plan(
            repo.path(),
            &plan(&repo, vec![reword("two"), reword("one")]),
        )
        .unwrap();
        assert_eq!(repo.head_oid(), head);
    }

    #[test]
    fn squash_fixup_and_drop_run_as_planned() {
        let repo = history(&["one", "two", "three", "four"]);
        run_rebase_plan(
            repo.path(),
            &plan(
                &repo,
                vec![
                    RebaseEntryAction::Drop,
                    RebaseEntryAction::Fixup,
                    RebaseEntryAction::Squash,
                    RebaseEntryAction::Pick,
                ],
            ),
        )
        .unwrap();
        assert_eq!(subjects(&repo), vec!["one", "base"]);
        assert_eq!(git(&repo, &["log", "-1", "--format=%B"]), "one\n\ntwo");
        assert!(repo.path().join("2.txt").exists());
        assert!(!repo.path().join("3.txt").exists());
    }

    #[test]
    fn dropping_every_commit_goes_back_to_the_base() {
        let repo = history(&["one", "two"]);
        let outcome = run_rebase_plan(
            repo.path(),
            &plan(
                &repo,
                vec![RebaseEntryAction::Drop, RebaseEntryAction::Drop],
            ),
        )
        .unwrap();
        assert_eq!(outcome, RebaseOutcome::Finished);
        assert_eq!(subjects(&repo), vec!["base"]);
    }

    #[test]
    fn a_squash_needs_a_kept_commit_before_it() {
        use RebaseEntryAction::{Drop, Fixup, Pick, Squash};
        let ok = |actions: &[RebaseEntryAction]| squashes_have_a_target(actions.iter());
        assert!(ok(&[Squash, Pick]));
        assert!(ok(&[Fixup, Squash, reword("x")]));
        assert!(ok(&[Drop, Drop]));
        assert!(!ok(&[Pick, Squash]));
        assert!(!ok(&[Pick, Fixup, Drop]));
        assert!(!ok(&[Squash]));
    }

    #[test]
    fn a_plan_git_could_not_start_is_refused_before_it_runs() {
        let repo = history(&["one", "two"]);
        let head = repo.head_oid();
        let error = run_rebase_plan(
            repo.path(),
            &plan(
                &repo,
                vec![RebaseEntryAction::Pick, RebaseEntryAction::Squash],
            ),
        )
        .unwrap_err();
        assert!(error.to_string().contains("squash"), "got {error}");
        assert_eq!(state(&repo), git2::RepositoryState::Clean);
        assert_eq!(repo.head_oid(), head);
    }

    /// Reordering two commits that change the same line stops the rebase with
    /// a reword still to come.
    fn paused_on_a_conflict_before_a_reword() -> TempRepo {
        let repo = history(&[]);
        repo.commit_file("base.txt", "first\n", "first");
        repo.commit_file("base.txt", "second\n", "second");
        repo.commit_file("other.txt", "other\n", "other\n\nbody\n");
        let mut entries = plan(
            &repo,
            vec![
                reword("other, reworded"),
                RebaseEntryAction::Pick,
                RebaseEntryAction::Pick,
            ],
        );
        entries.swap(1, 2);
        let outcome = run_rebase_plan(repo.path(), &entries).unwrap();
        assert!(
            matches!(outcome, RebaseOutcome::Conflicts(_)),
            "{outcome:?}"
        );
        repo
    }

    #[test]
    fn a_paused_rebase_still_rewords_once_it_is_carried_on() {
        let repo = paused_on_a_conflict_before_a_reword();
        // `second` conflicts, and without it `first` applies as it was.
        assert_eq!(skip_in_progress_operation(repo.path()).unwrap(), None);
        assert_eq!(state(&repo), git2::RepositoryState::Clean);
        assert_eq!(subjects(&repo), vec!["other, reworded", "first", "base"]);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "other, reworded\n\nbody"
        );
        assert!(
            !repo.repo().path().join("rebase-merge").exists(),
            "nothing of the plan is left behind"
        );
    }

    #[test]
    fn nothing_can_be_skipped_in_a_clean_repository() {
        let repo = history(&["one"]);
        assert!(skip_in_progress_operation(repo.path()).is_err());
    }

    #[test]
    fn a_linked_worktree_is_rebased_on_its_own_branch() {
        let repo = history(&["one\n\nbody\n"]);
        let main = repo.head_oid();
        let parent = tempfile::tempdir().unwrap();
        let linked = parent.path().join("linked");
        git(
            &repo,
            &["worktree", "add", "-b", "side", &linked.to_string_lossy()],
        );

        run_rebase_plan(&linked, &plan(&repo, vec![reword("side one")])).unwrap();

        assert_eq!(repo.repo().refname_to_id("refs/heads/main").unwrap(), main);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B", "side"]),
            "side one\n\nbody"
        );
    }

    #[test]
    fn progress_and_advice_are_left_out_of_the_output() {
        assert_eq!(
            essential_output(
                "Rebasing (1/2)\rRebasing (2/2)\rerror: could not apply abc\n\
                 hint: run git rebase --continue\n\nCONFLICT (content)\n"
            ),
            "error: could not apply abc\nCONFLICT (content)"
        );
        assert_eq!(
            stopped_commit("error: could not apply abc... x\nCould not apply abc... x\nCONFLICT"),
            "Could not apply abc... x"
        );
    }
}
