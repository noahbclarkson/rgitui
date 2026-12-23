//! Merging, cherry-picking and reverting, and carrying on with or calling off
//! whichever of them (or a rebase, a mailbox, a bisect) is stopped half-way.
//!
//! git does the work and keeps its own state files, so an operation started
//! here can be finished in a terminal and the other way round, uncommitted
//! changes the operation does not touch are left alone, and calling it off
//! puts back exactly what it changed. Merge commits are the exception: git
//! stops before committing them and [`write_commit`] does that, so hooks,
//! signing and the identity check work as they do for any other commit.

use std::path::Path;

use anyhow::Result;
use git2::Repository;
use rgitui_i18n::{msg, Message};
use rgitui_settings::{current_git_auth_runtime, GitAuthRuntime};

use crate::types::*;

use super::autostash::{pending_autostash, restore_autostash, AutostashRestore};
use super::checkout::{ensure_nothing_in_progress, git_output, git_said, refusal};
use super::failure::{failure, OperationFailure};
use super::hooks::{CommitHookKind, CommitHookPlan, Hooks};
use super::identity::commit_signature;
use super::local_ops::{format_path_list, write_commit, NewCommit};
use super::messages::error;
use super::signing::{resolve_sign_plan, GitSigningConfig};

/// The message git prepared for the commit that concludes the operation
/// stopped in `worktree_path`, without its comments. `None` when nothing is
/// stopped there or there is no message.
pub fn prepared_commit_message(worktree_path: &Path) -> Option<String> {
    let repo = Repository::open(worktree_path).ok()?;
    if matches!(
        repo.state(),
        git2::RepositoryState::Clean | git2::RepositoryState::Bisect
    ) {
        return None;
    }
    merge_message(&repo)
}

/// The message of the last commit in `worktree_path`.
pub fn head_commit_message(worktree_path: &Path) -> Option<String> {
    let repo = Repository::open(worktree_path).ok()?;
    let head = repo.head().ok()?.peel_to_commit().ok()?;
    Some(String::from_utf8_lossy(head.message_bytes()).into_owned())
}

/// `MERGE_MSG` without its comments (the list of conflicts), if that leaves
/// anything.
fn merge_message(repo: &Repository) -> Option<String> {
    let message = std::fs::read(repo.path().join("MERGE_MSG")).ok()?;
    let message = git2::message_prettify(
        &*String::from_utf8_lossy(&message),
        Some(comment_char(repo)),
    )
    .ok()?;
    (!message.trim().is_empty()).then_some(message)
}

/// The character that starts a comment in a commit message.
fn comment_char(repo: &Repository) -> u8 {
    repo.config()
        .and_then(|config| {
            config
                .get_string("core.commentString")
                .or_else(|_| config.get_string("core.commentChar"))
        })
        .ok()
        .filter(|value| value != "auto")
        .and_then(|value| value.bytes().next())
        .unwrap_or(b'#')
}

/// The commits in `MERGE_HEAD`: what is being merged. Empty when no merge is
/// in progress.
pub(super) fn merge_heads(repo: &Repository) -> Result<Vec<git2::Oid>> {
    let Ok(contents) = std::fs::read_to_string(repo.path().join("MERGE_HEAD")) else {
        return Ok(Vec::new());
    };
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| Ok(git2::Oid::from_str(line)?))
        .collect()
}

/// The commit being cherry-picked, when one is stopped in `repo`.
pub(super) fn cherry_pick_head<'repo>(repo: &'repo Repository) -> Option<git2::Commit<'repo>> {
    repo.find_reference("CHERRY_PICK_HEAD")
        .ok()?
        .peel_to_commit()
        .ok()
}

/// Forget the merge, cherry-pick or revert a commit has just concluded.
///
/// `Repository::cleanup_state` would also delete a bisect's log, and the state
/// of the sequence or rebase the commit was only one step of.
pub(super) fn clear_concluded_state(repo: &Repository) {
    for name in [
        "MERGE_HEAD",
        "MERGE_MODE",
        "MERGE_MSG",
        "MERGE_RR",
        "AUTO_MERGE",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ] {
        match std::fs::remove_file(repo.path().join(name)) {
            Ok(()) => {}
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {}
            Err(cause) => log::warn!("Could not remove {name}: {cause}"),
        }
    }
}

/// Go on with the commits left in a multi-commit cherry-pick or revert, after
/// the step it was stopped at has been committed. Without this the rest would
/// be left behind with nothing on screen saying so: a repository between two
/// steps looks as if nothing were in progress.
///
/// Stopping again at a later commit is not a failure of the commit just made;
/// it shows as that step's own conflict.
pub(super) fn resume_sequence(worktree_path: &Path, repo: &Repository, subcommand: &str) {
    if !repo.path().join("sequencer").join("todo").exists() {
        return;
    }
    if let Err(cause) = run_continue_subcommand(worktree_path, subcommand) {
        log::info!("{subcommand} stopped again: {cause}");
    }
}

/// `-c` options that make git sign commits as the settings say, for the
/// commands that write commits themselves.
fn signing_options(repo: &Repository, runtime: &GitAuthRuntime) -> Result<Vec<String>> {
    let config = GitSigningConfig::read(&repo.config()?);
    let plan = resolve_sign_plan(
        runtime.signing_mode,
        runtime.signing_key.as_deref(),
        &config,
    );
    let mut options = vec![format!("commit.gpgsign={}", plan.is_some())];
    if let Some(plan) = plan {
        options.push(format!("gpg.format={}", plan.format.config_name()));
        options.extend(plan.key.map(|key| format!("user.signingkey={key}")));
    }
    Ok(options
        .into_iter()
        .flat_map(|option| ["-c".to_string(), option])
        .collect())
}

/// Whether committing `repo`'s index would change nothing.
pub(super) fn index_matches_head(repo: &Repository) -> Result<bool> {
    let mut index = repo.index()?;
    index.read(true)?;
    if index.has_conflicts() {
        return Ok(false);
    }
    match repo.head() {
        Ok(head) => Ok(index.write_tree()? == head.peel_to_tree()?.id()),
        Err(_) => Ok(index.is_empty()),
    }
}

/// How a merge ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeOutcome {
    UpToDate,
    FastForward,
    Merged,
    /// Stopped with this many conflicted files.
    Conflicts(usize),
}

/// Merge the local or remote-tracking branch `name` into whatever is checked
/// out in `worktree_path`, following `merge.ff`.
pub(super) fn merge_in(
    worktree_path: &Path,
    name: &str,
    runtime: &GitAuthRuntime,
) -> Result<(MergeOutcome, Option<AutostashRestore>)> {
    let repo = Repository::open(worktree_path)?;
    ensure_nothing_in_progress(&repo, GitOperationKind::Merge)?;
    let branch = repo
        .find_branch(name, git2::BranchType::Local)
        .or_else(|_| repo.find_branch(name, git2::BranchType::Remote))
        .map_err(|_| error(msg!("git.error.branch_not_found", branch = name)))?;
    let theirs = repo.reference_to_annotated_commit(branch.get())?;
    let (analysis, preference) = repo.merge_analysis(&[&theirs])?;
    if analysis.is_up_to_date() {
        return Ok((MergeOutcome::UpToDate, None));
    }
    // A tag of the same name would win over the branch. Otherwise the plain
    // name goes in, because git's message quotes it.
    let revision = if repo.find_reference(&format!("refs/tags/{name}")).is_ok() {
        branch.get().name()?.trim_start_matches("refs/").to_string()
    } else {
        name.to_string()
    };

    // `merge.ff = false` asks for a merge commit even where none is needed.
    // There is nothing to merge into on a branch without commits.
    if analysis.is_unborn() || (analysis.is_fast_forward() && !preference.is_no_fast_forward()) {
        let output = git_output(worktree_path, &["merge", "--ff-only", &revision])?;
        if !output.status.success() {
            return Err(refusal(
                worktree_path,
                &output,
                GitOperationKind::Merge,
                None,
            ));
        }
        // Under `merge.autoStash` git has put the changes back already;
        // unmerged entries are the sign that this conflicted.
        let autostash = Repository::open(worktree_path)?
            .index()?
            .has_conflicts()
            .then_some(AutostashRestore::Conflicted);
        return Ok((MergeOutcome::FastForward, autostash));
    }
    if preference.is_fastforward_only() {
        return Err(error(msg!("git.error.merge_ff_only", branch = name)));
    }

    // Checked before merging, so a missing identity does not leave a merge
    // half-done behind it.
    commit_signature(&repo)?;
    let output = git_output(
        worktree_path,
        &["merge", "--no-ff", "--no-commit", &revision],
    )?;
    let repo = Repository::open(worktree_path)?;
    if output.status.success() {
        // As `git merge` does: a failing pre-merge-commit hook leaves the
        // merge staged and in progress, to be committed.
        let pending = pending_autostash(&repo);
        finish_merge_commit(
            &repo,
            CommitHookKind::AutoMerge,
            Some(format!("merge {name}: Merge made")),
            runtime,
        )?;
        let autostash = pending.map(|pending| restore_autostash(worktree_path, &pending));
        return Ok((MergeOutcome::Merged, autostash));
    }
    if repo.state() == git2::RepositoryState::Merge {
        let conflicts = repo.index()?.conflicts()?.count();
        return Ok((MergeOutcome::Conflicts(conflicts), None));
    }
    Err(refusal(
        worktree_path,
        &output,
        GitOperationKind::Merge,
        None,
    ))
}

/// Commit the resolved merge in `repo` with its stored `MERGE_MSG`, exactly as
/// `git merge --continue` does: the index is committed as the user staged it,
/// with `MERGE_HEAD`'s commits as the extra parents. Untracked and unstaged
/// working-tree changes are deliberately left out of the merge commit.
fn finish_merge_commit(
    repo: &Repository,
    kind: CommitHookKind,
    reflog: Option<String>,
    runtime: &GitAuthRuntime,
) -> Result<String> {
    let merged = merge_heads(repo)?;
    if merged.is_empty() {
        return Err(error(msg!("git.error.not_merging")));
    }

    let sig = commit_signature(repo)?;
    let hooks = Hooks::for_repo(repo)?;
    let plan = CommitHookPlan::new(kind, runtime.skip_commit_hooks);
    hooks.run_pre(&plan)?;

    // The hook may have restaged files.
    let mut index = repo.index()?;
    index.read(true)?;
    let tree = repo.find_tree(index.write_tree()?)?;

    let message = merge_message(repo).unwrap_or_else(|| "Merge commit".to_string());
    let message = hooks.run_message_hooks(&plan, &message)?;
    let summary = message.lines().next().unwrap_or("Merge commit").to_string();

    let head_commit = repo.head()?.peel_to_commit()?;
    let replaces = head_commit.id();
    let mut parents = vec![head_commit];
    for oid in merged {
        parents.push(repo.find_commit(oid)?);
    }
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    write_commit(
        repo,
        &NewCommit {
            author: &sig,
            committer: &sig,
            message: &message,
            tree: &tree,
            parents: &parent_refs,
            replaces: Some(replaces),
            reflog: reflog.unwrap_or_else(|| format!("commit (merge): {summary}")),
        },
        runtime,
    )?;
    clear_concluded_state(repo);
    hooks.run_post(&plan);

    Ok(summary)
}

/// Applying one commit to the current branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Apply {
    CherryPick,
    Revert,
}

impl Apply {
    fn subcommand(self) -> &'static str {
        match self {
            Apply::CherryPick => "cherry-pick",
            Apply::Revert => "revert",
        }
    }

    pub(super) fn operation(self) -> GitOperationKind {
        match self {
            Apply::CherryPick => GitOperationKind::CherryPick,
            Apply::Revert => GitOperationKind::Revert,
        }
    }
}

/// How applying a commit ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Applied {
    /// A commit was made.
    Committed {
        /// The applied commit's subject.
        summary: String,
        /// It was a merge, so what it changed against its first parent was
        /// applied.
        of_merge: bool,
    },
    Conflicts,
}

/// Cherry-pick or revert `oid` in `worktree_path`, committing the result with
/// the message and author git gives it.
pub(super) fn apply_commit_in(
    worktree_path: &Path,
    oid: git2::Oid,
    apply: Apply,
    runtime: &GitAuthRuntime,
) -> Result<Applied> {
    let repo = Repository::open(worktree_path)?;
    ensure_nothing_in_progress(&repo, apply.operation())?;
    commit_signature(&repo)?;
    let (summary, of_merge) = {
        let commit = repo.find_commit(oid)?;
        (
            commit.summary().ok().flatten().unwrap_or("").to_string(),
            commit.parent_count() > 1,
        )
    };

    let subcommand = apply.subcommand();
    let mut args = signing_options(&repo, runtime)?;
    args.push(subcommand.to_string());
    if apply == Apply::Revert {
        args.push("--no-edit".to_string());
    }
    if of_merge {
        // What the merge brought in, seen from the branch it was merged into.
        args.extend(["-m".to_string(), "1".to_string()]);
    }
    args.push(oid.to_string());
    let output = git_output(worktree_path, &args)?;
    if output.status.success() {
        return Ok(Applied::Committed { summary, of_merge });
    }

    let repo = Repository::open(worktree_path)?;
    let stopped = repo.state() != git2::RepositoryState::Clean
        && repo.state() != git2::RepositoryState::Bisect;
    if stopped && repo.index()?.has_conflicts() {
        return Ok(Applied::Conflicts);
    }
    // A commit whose changes are here already leaves nothing to commit. git
    // stops a cherry-pick there; stopping would only leave the user something
    // to clean up.
    let said = String::from_utf8_lossy(&output.stdout);
    let nothing_to_commit =
        said.contains("nothing to commit") || said.contains("no changes added to commit");
    if nothing_to_commit && index_matches_head(&repo)? {
        if stopped {
            run_abort(worktree_path, subcommand)?;
        } else {
            clear_concluded_state(&repo);
        }
        return Err(error(match apply {
            Apply::CherryPick => msg!("git.cherry_pick.empty"),
            Apply::Revert => msg!("git.revert.empty"),
        }));
    }
    Err(refusal(worktree_path, &output, apply.operation(), None))
}

/// Run `git <subcommand> --continue` in `worktree_path`.
///
/// libgit2 has no sequencer, so cherry-pick, revert, mailbox application and
/// rebase can only be carried forward by the git CLI. Each of those accepts
/// `--continue` on its own and rejects any other flag alongside it, so the
/// editor is suppressed through the environment rather than with `--no-edit`;
/// the message git already stored for the stopped step is reused as-is.
fn run_continue_subcommand(worktree_path: &Path, subcommand: &str) -> Result<String> {
    let repo = Repository::open(worktree_path)?;
    let mut args = if matches!(subcommand, "cherry-pick" | "revert") {
        signing_options(&repo, &current_git_auth_runtime())?
    } else {
        Vec::new()
    };
    args.extend([subcommand.to_string(), "--continue".to_string()]);
    let output = git_output(worktree_path, &args)?;
    if !output.status.success() {
        // Nothing conflicted before this, so what does now is the next commit.
        if Repository::open(worktree_path)?.index()?.has_conflicts() {
            return Err(failure(
                OperationFailure::StoppedOnConflict,
                msg!("git.continue.next_conflicts"),
            ));
        }
        anyhow::bail!(
            "git {} --continue failed: {}",
            subcommand,
            git_said(&output)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Ok(stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Operation continued")
        .to_string())
}

/// Run `git <subcommand> --abort` in `worktree_path`. git undoes only what the
/// operation did, keeping changes it had nothing to do with, and reapplies the
/// stash it made before starting, if it made one.
pub(super) fn run_abort(worktree_path: &Path, subcommand: &str) -> Result<()> {
    let output = git_output(worktree_path, &[subcommand, "--abort"])?;
    if output.status.success() {
        return Ok(());
    }
    // An edit made since the operation staged the file: git will not throw it
    // away.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let edited: Vec<String> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("error: Entry '"))
        .filter_map(|line| line.split_once("' not uptodate"))
        .map(|(path, _)| path.to_string())
        .collect();
    if !edited.is_empty() {
        return Err(error(msg!(
            "git.error.abort_unstaged_edits",
            paths = format_path_list(&edited)
        )));
    }
    anyhow::bail!("git {} --abort failed: {}", subcommand, git_said(&output))
}

/// Abort the operation stopped in `worktree_path`, putting back what it
/// changed. A bisect goes back to the branch it started from.
///
/// If git stashed uncommitted changes before the operation started (see
/// [`super::autostash`]), it reapplies them, and how that went is returned.
pub(super) fn abort_in_progress_operation(
    worktree_path: &Path,
) -> Result<Option<AutostashRestore>> {
    let (state, autostash) = {
        let repo = Repository::open(worktree_path)?;
        (
            RepoState::from_git2(repo.state()),
            // Read before the abort deletes git's record of it.
            pending_autostash(&repo),
        )
    };
    if state == RepoState::Bisect {
        let output = git_output(worktree_path, &["bisect", "reset"])?;
        if !output.status.success() {
            return Err(error(Message::verbatim(git_said(&output))));
        }
        return Ok(None);
    }
    let Some(subcommand) = state.continue_subcommand() else {
        return Err(error(msg!("git.error.nothing_to_abort")));
    };
    run_abort(worktree_path, subcommand)?;

    let conflicted = Repository::open(worktree_path)?.index()?.has_conflicts();
    Ok(autostash.map(|_| {
        if conflicted {
            AutostashRestore::Conflicted
        } else {
            AutostashRestore::Applied
        }
    }))
}

/// Carry the operation stopped in `worktree_path` forward, returning a one-line
/// summary and, when git had stashed uncommitted changes before the operation,
/// how reapplying them went.
pub(super) fn continue_in_progress_operation(
    worktree_path: &Path,
) -> Result<(Message, Option<AutostashRestore>)> {
    let repo = Repository::open(worktree_path)?;
    let state = RepoState::from_git2(repo.state());

    if repo.index()?.has_conflicts() {
        return Err(error(msg!("git.error.unresolved_conflicts")));
    }

    match state.continue_subcommand() {
        Some("merge") => {
            // libgit2 commits the merge, so giving back what git stashed
            // before it falls to us as well.
            let pending = pending_autostash(&repo);
            let summary = finish_merge_commit(
                &repo,
                CommitHookKind::ConcludeMerge,
                None,
                &current_git_auth_runtime(),
            )?;
            drop(repo);
            let autostash = pending.map(|pending| restore_autostash(worktree_path, &pending));
            Ok((Message::verbatim(summary), autostash))
        }
        // Every conflict was resolved in favour of what was here already. git
        // refuses to continue then and says to skip the commit instead.
        Some(subcommand @ ("cherry-pick" | "revert")) if index_matches_head(&repo)? => {
            drop(repo);
            let output = git_output(worktree_path, &[subcommand, "--skip"])?;
            if !output.status.success() {
                return Err(error(Message::verbatim(git_said(&output))));
            }
            Ok((msg!("git.continue.skipped_empty"), None))
        }
        Some(subcommand) => {
            drop(repo);
            let summary = run_continue_subcommand(worktree_path, subcommand)?;
            // Git reapplies its own autostash when it finishes the operation.
            // It still exits successfully when that conflicts, leaving
            // unmerged entries behind a finished operation as the only sign.
            let repo = Repository::open(worktree_path)?;
            let autostash = (repo.state() == git2::RepositoryState::Clean
                && repo.index()?.has_conflicts())
            .then_some(AutostashRestore::Conflicted);
            Ok((Message::verbatim(summary), autostash))
        }
        None => Err(error(msg!(
            "git.error.nothing_to_continue",
            operation = state.operation()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::failure::{failure_of, OperationFailure};
    use super::*;
    use rgitui_settings::SigningMode;
    use rgitui_test_support::TempRepo;

    fn unsigned() -> GitAuthRuntime {
        GitAuthRuntime {
            signing_mode: SigningMode::Off,
            ..Default::default()
        }
    }

    fn git(repo: &TempRepo, args: &[&str]) -> String {
        let output = git_output(repo.path(), args).unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn read(repo: &TempRepo, file: &str) -> String {
        std::fs::read_to_string(repo.path().join(file))
            .unwrap()
            .replace("\r\n", "\n")
    }

    fn state(repo: &TempRepo) -> RepoState {
        RepoState::from_git2(Repository::open(repo.path()).unwrap().state())
    }

    fn oid(repo: &TempRepo, revision: &str) -> git2::Oid {
        git2::Oid::from_str(&git(repo, &["rev-parse", revision])).unwrap()
    }

    fn resolve(repo: &TempRepo, contents: &str) {
        repo.write_file("shared.txt", contents);
        git(repo, &["add", "shared.txt"]);
    }

    fn merge(repo: &TempRepo, name: &str) -> Result<MergeOutcome> {
        merge_in(repo.path(), name, &unsigned()).map(|(outcome, _)| outcome)
    }

    fn pick(repo: &TempRepo, revision: &str) -> Result<Applied> {
        apply_commit_in(
            repo.path(),
            oid(repo, revision),
            Apply::CherryPick,
            &unsigned(),
        )
    }

    fn revert(repo: &TempRepo, revision: &str) -> Result<Applied> {
        apply_commit_in(repo.path(), oid(repo, revision), Apply::Revert, &unsigned())
    }

    /// Commits through git, which reads the index afresh: `TempRepo`'s own
    /// handle keeps the one from before a checkout.
    fn commit_with_git(repo: &TempRepo, author: &str, file: &str, contents: &str, message: &str) {
        repo.write_file(file, contents);
        git(repo, &["add", file]);
        let author = format!("{author} <{author}@example.com>");
        git(repo, &["commit", "-m", message, "--author", &author]);
    }

    /// `main` and `other` each changed `shared.txt` since they parted, so they
    /// conflict there. `other` first added `added.txt`; `mine.txt` is the same
    /// on both.
    fn conflicting_branches() -> TempRepo {
        let repo = TempRepo::init();
        git(&repo, &["config", "commit.gpgsign", "false"]);
        repo.commit_file("mine.txt", "mine\n", "mine");
        repo.commit_file("shared.txt", "base\n", "shared");
        git(&repo, &["checkout", "-b", "other"]);
        commit_with_git(&repo, "Alice", "added.txt", "added\n", "add added");
        commit_with_git(&repo, "Alice", "shared.txt", "other\n", "change shared");
        git(&repo, &["checkout", "main"]);
        commit_with_git(&repo, "Me", "shared.txt", "main\n", "change shared here");
        repo
    }

    #[test]
    fn a_merge_carries_an_unrelated_change_over_and_commits_only_the_merge() {
        let repo = conflicting_branches();
        git(&repo, &["branch", "clean", "other~1"]);
        repo.write_file("mine.txt", "edited\n");

        assert_eq!(merge(&repo, "clean").unwrap(), MergeOutcome::Merged);

        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(git(&repo, &["status", "--porcelain"]), "M mine.txt");
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD^2", "-1"]), "1");
        assert!(git(&repo, &["log", "-1", "--format=%B"]).starts_with("Merge branch 'clean'"));
    }

    #[test]
    fn a_merge_into_another_branch_says_which() {
        let repo = conflicting_branches();
        git(&repo, &["checkout", "-b", "topic"]);
        git(&repo, &["branch", "clean", "other~1"]);
        merge(&repo, "clean").unwrap();
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "Merge branch 'clean' into topic"
        );
    }

    #[test]
    fn a_merge_that_would_overwrite_a_change_names_it_and_does_nothing() {
        let repo = conflicting_branches();
        repo.write_file("shared.txt", "edited\n");
        let head = repo.head_oid();

        let error = merge(&repo, "other").unwrap_err();

        assert!(
            matches!(
                failure_of(&error),
                Some(OperationFailure::LocalChangesInTheWay { files, .. })
                    if files == ["shared.txt"]
            ),
            "{error}"
        );
        assert_eq!(repo.head_oid(), head);
        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(read(&repo, "shared.txt"), "edited\n");
    }

    #[test]
    fn staged_changes_stop_a_merge_and_are_named() {
        let repo = conflicting_branches();
        repo.write_file("mine.txt", "edited\n");
        git(&repo, &["add", "mine.txt"]);
        for error in [
            merge(&repo, "other").unwrap_err(),
            pick(&repo, "other~1").unwrap_err(),
        ] {
            assert!(error.to_string().contains("staged: mine.txt"), "{error}");
        }
    }

    #[test]
    fn a_detached_head_is_fast_forwarded() {
        let repo = conflicting_branches();
        git(&repo, &["checkout", "--detach", "other~1"]);
        assert_eq!(merge(&repo, "other").unwrap(), MergeOutcome::FastForward);
        assert_eq!(
            git(&repo, &["rev-parse", "HEAD"]),
            oid(&repo, "other").to_string()
        );
        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
        assert_eq!(merge(&repo, "other").unwrap(), MergeOutcome::UpToDate);
    }

    #[test]
    fn merge_ff_is_followed() {
        let repo = conflicting_branches();
        git(&repo, &["checkout", "-b", "behind", "other~1"]);
        git(&repo, &["config", "merge.ff", "false"]);
        assert_eq!(merge(&repo, "other").unwrap(), MergeOutcome::Merged);

        git(&repo, &["config", "merge.ff", "only"]);
        git(&repo, &["checkout", "main"]);
        let error = merge(&repo, "other").unwrap_err();
        assert!(error.to_string().contains("merge.ff"), "{error}");
        assert_eq!(state(&repo), RepoState::Clean);
    }

    #[test]
    fn a_tag_with_the_branch_s_name_is_not_merged_instead() {
        let repo = conflicting_branches();
        git(&repo, &["branch", "clean", "other~1"]);
        git(&repo, &["tag", "clean", "main"]);
        assert_eq!(merge(&repo, "clean").unwrap(), MergeOutcome::Merged);
        assert!(repo.path().join("added.txt").exists());
    }

    #[test]
    fn merging_in_a_linked_worktree_leaves_the_main_one_alone() {
        let repo = conflicting_branches();
        git(&repo, &["branch", "clean", "other~1"]);
        let main_head = repo.head_oid();
        let linked = repo.path().join("..").join(format!(
            "{}-merge",
            repo.path().file_name().unwrap().to_string_lossy()
        ));
        git(
            &repo,
            &["worktree", "add", "-b", "wt", &linked.to_string_lossy()],
        );

        let outcome = merge_in(&linked, "clean", &unsigned());
        let merged = linked.join("added.txt").exists();
        std::fs::remove_dir_all(&linked).unwrap();

        assert_eq!(outcome.unwrap().0, MergeOutcome::Merged);
        assert!(merged);
        assert_eq!(repo.head_oid(), main_head);
        assert!(!repo.path().join("added.txt").exists());
        assert_ne!(oid(&repo, "wt"), main_head);
    }

    #[test]
    fn continuing_a_merge_leaves_the_conflict_comments_out() {
        let repo = conflicting_branches();
        assert_eq!(merge(&repo, "other").unwrap(), MergeOutcome::Conflicts(1));
        assert!(
            std::fs::read_to_string(repo.path().join(".git/MERGE_MSG"))
                .unwrap()
                .contains("# Conflicts:"),
            "git writes the comments this is about"
        );
        assert_eq!(
            prepared_commit_message(repo.path()).as_deref(),
            Some("Merge branch 'other'\n")
        );

        resolve(&repo, "both\n");
        continue_in_progress_operation(repo.path()).unwrap();

        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "Merge branch 'other'"
        );
        assert_eq!(prepared_commit_message(repo.path()), None);
    }

    #[test]
    fn the_configured_comment_character_is_used() {
        let repo = conflicting_branches();
        git(&repo, &["config", "core.commentChar", ";"]);
        merge(&repo, "other").unwrap();
        std::fs::write(
            repo.path().join(".git/MERGE_MSG"),
            "Merge\n\n#42 is fixed\n; Conflicts:\n;\tshared.txt\n",
        )
        .unwrap();
        assert_eq!(
            prepared_commit_message(repo.path()).as_deref(),
            Some("Merge\n\n#42 is fixed\n")
        );
    }

    #[test]
    fn aborting_keeps_changes_the_operation_had_nothing_to_do_with() {
        for start in ["merge", "cherry-pick", "revert"] {
            let repo = conflicting_branches();
            repo.write_file("mine.txt", "edited\n");
            let head = repo.head_oid();
            match start {
                "merge" => assert_eq!(merge(&repo, "other").unwrap(), MergeOutcome::Conflicts(1)),
                "cherry-pick" => assert_eq!(pick(&repo, "other").unwrap(), Applied::Conflicts),
                _ => assert_eq!(revert(&repo, "other").unwrap(), Applied::Conflicts),
            }

            abort_in_progress_operation(repo.path()).unwrap();

            assert_eq!(state(&repo), RepoState::Clean, "{start}");
            assert_eq!(repo.head_oid(), head, "{start}");
            assert_eq!(read(&repo, "mine.txt"), "edited\n", "{start}");
            assert_eq!(read(&repo, "shared.txt"), "main\n", "{start}");
        }
    }

    #[test]
    fn aborting_does_not_throw_away_an_edit_made_after_resolving() {
        let repo = conflicting_branches();
        merge(&repo, "other").unwrap();
        resolve(&repo, "both\n");
        repo.write_file("shared.txt", "edited further\n");

        let error = abort_in_progress_operation(repo.path()).unwrap_err();

        assert!(error.to_string().contains("edits to shared.txt"), "{error}");
        assert_eq!(read(&repo, "shared.txt"), "edited further\n");
    }

    #[test]
    fn aborting_a_bisect_ends_it_and_keeps_changes() {
        let repo = conflicting_branches();
        git(&repo, &["bisect", "start", "HEAD", "HEAD~2"]);
        assert_eq!(state(&repo), RepoState::Bisect);
        repo.write_file("mine.txt", "edited\n");

        abort_in_progress_operation(repo.path()).unwrap();

        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
        assert_eq!(read(&repo, "mine.txt"), "edited\n");
    }

    #[test]
    fn aborting_with_nothing_in_progress_touches_nothing() {
        let repo = conflicting_branches();
        repo.write_file("mine.txt", "edited\n");
        abort_in_progress_operation(repo.path()).unwrap_err();
        assert_eq!(read(&repo, "mine.txt"), "edited\n");
    }

    #[test]
    fn a_cherry_pick_commits_with_the_original_author_and_message() {
        let repo = conflicting_branches();
        repo.write_file("mine.txt", "edited\n");
        assert_eq!(
            pick(&repo, "other~1").unwrap(),
            Applied::Committed {
                summary: "add added".into(),
                of_merge: false
            }
        );
        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%an|%cn|%s"]),
            format!("Alice|{}|add added", TempRepo::AUTHOR_NAME)
        );
        assert_eq!(git(&repo, &["status", "--porcelain"]), "M mine.txt");
    }

    #[test]
    fn a_revert_commits_and_says_what_it_reverts() {
        let repo = conflicting_branches();
        let reverted = repo.head_oid();
        revert(&repo, "HEAD").unwrap();
        assert_eq!(read(&repo, "shared.txt"), "base\n");
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            format!("Revert \"change shared here\"\n\nThis reverts commit {reverted}.")
        );
    }

    #[test]
    fn a_merge_commit_is_reverted_and_picked_against_its_first_parent() {
        let repo = conflicting_branches();
        git(&repo, &["branch", "clean", "other~1"]);
        merge(&repo, "clean").unwrap();
        let merged = oid(&repo, "HEAD").to_string();

        assert!(matches!(
            revert(&repo, &merged).unwrap(),
            Applied::Committed { of_merge: true, .. }
        ));
        assert!(!repo.path().join("added.txt").exists());

        assert!(matches!(
            pick(&repo, &merged).unwrap(),
            Applied::Committed { of_merge: true, .. }
        ));
        assert!(repo.path().join("added.txt").exists());
    }

    #[test]
    fn applying_what_is_already_there_says_so_and_leaves_nothing_stopped() {
        let repo = conflicting_branches();
        repo.write_file("mine.txt", "edited\n");
        pick(&repo, "other~1").unwrap();
        let head = repo.head_oid();

        let error = pick(&repo, "other~1").unwrap_err();
        assert!(
            error.to_string().contains("nothing to cherry-pick"),
            "{error}"
        );
        assert_eq!(state(&repo), RepoState::Clean);

        revert(&repo, "HEAD").unwrap();
        let error = revert(&repo, &head.to_string()).unwrap_err();
        assert!(error.to_string().contains("nothing to revert"), "{error}");
        assert_eq!(state(&repo), RepoState::Clean);
        assert!(!repo.path().join(".git/MERGE_MSG").exists());
        assert_eq!(read(&repo, "mine.txt"), "edited\n");
    }

    #[test]
    fn continuing_a_cherry_pick_commits_it_without_the_conflict_comments() {
        let repo = conflicting_branches();
        assert_eq!(pick(&repo, "other").unwrap(), Applied::Conflicts);
        resolve(&repo, "both\n");
        continue_in_progress_operation(repo.path()).unwrap();
        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%an|%B"]),
            "Alice|change shared"
        );
    }

    #[test]
    fn continuing_a_cherry_pick_resolved_to_nothing_skips_it() {
        let repo = conflicting_branches();
        let head = repo.head_oid();
        pick(&repo, "other").unwrap();
        resolve(&repo, "main\n");
        let (summary, _) = continue_in_progress_operation(repo.path()).unwrap();
        assert!(summary.english().contains("skipped"));
        assert_eq!(state(&repo), RepoState::Clean);
        assert_eq!(repo.head_oid(), head);
    }

    #[test]
    fn continuing_reports_why_git_refused() {
        // Nothing is in progress, so `git cherry-pick --continue` fails; the
        // error has to carry git's reason rather than a bare exit status.
        let repo = conflicting_branches();
        let message = run_continue_subcommand(repo.path(), "cherry-pick")
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("cherry-pick --continue failed"),
            "unexpected error: {message}"
        );
        assert!(message.len() > "git cherry-pick --continue failed: ".len());
    }

    #[test]
    fn the_signing_settings_reach_git() {
        let repo = TempRepo::init();
        assert_eq!(
            signing_options(repo.repo(), &unsigned()).unwrap(),
            ["-c", "commit.gpgsign=false"]
        );
        let ssh = GitAuthRuntime {
            signing_mode: SigningMode::Ssh,
            signing_key: Some("~/.ssh/id.pub".into()),
            ..Default::default()
        };
        assert_eq!(
            signing_options(repo.repo(), &ssh).unwrap(),
            [
                "-c",
                "commit.gpgsign=true",
                "-c",
                "gpg.format=ssh",
                "-c",
                "user.signingkey=~/.ssh/id.pub"
            ]
        );
    }
}
