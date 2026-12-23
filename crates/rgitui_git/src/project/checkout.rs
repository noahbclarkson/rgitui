//! Moving a checkout to another branch, tag or commit, and reading why git
//! would not.
//!
//! These run `git checkout` rather than libgit2: git carries uncommitted
//! changes over when they do not collide, refuses before it has written
//! anything when they do, never moves a branch another worktree holds, and
//! runs the filters (LFS), sparse rules and `post-checkout` hook the
//! repository has.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use anyhow::{Context as _, Result};
use git2::Repository;
use rgitui_i18n::{msg, msgp, Message};

use crate::types::*;

use super::failure::{failure, OperationFailure};
use super::local_ops::{format_path_list, stash_save_in};
use super::messages::error;
use super::{git_command, head_branch_name};

/// Run `git` with `args` in `worktree_path`, with nothing it could wait on:
/// no terminal, and an editor that accepts the message as it is.
pub(super) fn git_output(worktree_path: &Path, args: &[impl AsRef<str>]) -> Result<Output> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    git_command()
        .current_dir(worktree_path)
        .args(&args)
        .env("GIT_EDITOR", ":")
        .env("GIT_SEQUENCE_EDITOR", ":")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("Failed to run git {}", args.join(" ")))
}

/// What a failed git command said, without its advice about other git commands.
pub(super) fn git_said(output: &Output) -> String {
    let text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|line| !line.starts_with("hint: "))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string()
    };
    let stderr = text(&output.stderr);
    if stderr.is_empty() {
        text(&output.stdout)
    } else {
        stderr
    }
}

/// The local files git named when it refused to overwrite them.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Collisions {
    /// Tracked files with uncommitted changes.
    pub(super) tracked: Vec<String>,
    pub(super) untracked: Vec<String>,
    /// The operation needs the index to match HEAD, and it does not. Git does
    /// not list the staged files in a form that can be read back.
    pub(super) index_dirty: bool,
}

impl Collisions {
    /// Read git's refusal, which [`git_command`] keeps in English.
    pub(super) fn parse(output: &str) -> Self {
        enum List {
            None,
            Tracked,
            Untracked,
        }
        let mut found = Self::default();
        let mut list = List::None;
        for line in output.lines() {
            // git's own lists are tab-indented; the merge strategy's refusal
            // over staged changes puts every path on one line after spaces.
            if let Some(path) = line.strip_prefix('\t') {
                match list {
                    List::None => {}
                    List::Tracked => found.tracked.push(path.trim().to_string()),
                    List::Untracked => found.untracked.push(path.trim().to_string()),
                }
                continue;
            }
            if line.starts_with("  ") && matches!(list, List::Tracked) {
                found.index_dirty = true;
                continue;
            }
            list = if line.contains("local changes to the following files would be overwritten") {
                List::Tracked
            } else if line.contains("untracked working tree files would be")
                || line.contains("would lose untracked files in them")
            {
                List::Untracked
            } else {
                List::None
            };
            if line.contains("your local changes would be overwritten by") {
                found.index_dirty = true;
            }
        }
        found
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracked.is_empty() && self.untracked.is_empty() && !self.index_dirty
    }
}

/// The error for `output`, a run of git for `operation` that failed: a typed
/// one naming the files when local changes were in its way, and git's own
/// words otherwise. `checkout` is what was being checked out, if anything.
pub(super) fn refusal(
    worktree_path: &Path,
    output: &Output,
    operation: GitOperationKind,
    checkout: Option<&CheckoutTarget>,
) -> anyhow::Error {
    let collisions = Collisions::parse(&String::from_utf8_lossy(&output.stderr));
    if collisions.is_empty() {
        return error(Message::verbatim(git_said(output)));
    }
    let blocked = |files: Vec<String>, untracked: bool, message: Message| {
        failure(
            OperationFailure::LocalChangesInTheWay {
                files,
                untracked,
                checkout: checkout.cloned(),
            },
            message,
        )
    };
    if collisions.index_dirty {
        let staged = Repository::open(worktree_path)
            .map_err(anyhow::Error::from)
            .and_then(|repo| staged_paths(&repo))
            .unwrap_or_default();
        let message = if staged.is_empty() {
            msg!("git.error.overwrite_local", operation = operation.name())
        } else {
            msg!(
                "git.error.staged_in_the_way",
                operation = operation.name(),
                paths = format_path_list(&staged)
            )
        };
        return blocked(staged, false, message);
    }
    let untracked = !collisions.untracked.is_empty();
    let files = [collisions.tracked, collisions.untracked].concat();
    let message = msgp!(
        "git.error.overwrite_paths",
        files.len(),
        operation = operation.name(),
        paths = format_path_list(&files)
    );
    blocked(files, untracked, message)
}

/// The files whose staged content differs from HEAD's.
fn staged_paths(repo: &Repository) -> Result<Vec<String>> {
    let head = repo.head().ok().and_then(|head| head.peel_to_tree().ok());
    let diff = repo.diff_tree_to_index(head.as_ref(), None, None)?;
    Ok(diff
        .deltas()
        .filter_map(|delta| delta.new_file().path().or(delta.old_file().path()))
        .map(|path| path.display().to_string())
        .collect())
}

/// Refuse `operation` while a merge, rebase, cherry-pick, revert or mailbox is
/// stopped half-way in `repo`: git would let a checkout drop its state.
pub(super) fn ensure_nothing_in_progress(
    repo: &Repository,
    operation: GitOperationKind,
) -> Result<()> {
    let state = RepoState::from_git2(repo.state());
    // Bisecting is done by checking commits out.
    if matches!(state, RepoState::Clean | RepoState::Bisect) {
        return Ok(());
    }
    Err(error(msg!(
        "git.error.operation_in_progress",
        operation = operation.name(),
        current = state.operation()
    )))
}

/// The checkout that has the local branch `name` checked out, if any does.
fn checkout_holding(repo: &Repository, name: &str) -> Option<PathBuf> {
    let refname = format!("refs/heads/{name}");
    let linked = repo.worktrees().ok()?;
    let linked = linked
        .iter()
        .filter_map(|name| name.ok().flatten())
        .filter_map(|name| repo.find_worktree(name).ok())
        .filter_map(|worktree| Repository::open_from_worktree(&worktree).ok());
    Repository::open(repo.commondir())
        .ok()
        .into_iter()
        .filter(|main| !main.is_bare())
        .chain(linked)
        .find(|checkout| {
            checkout.find_reference("HEAD").is_ok_and(
                |head| matches!(head.symbolic_target(), Ok(Some(target)) if target == refname),
            )
        })
        .and_then(|checkout| checkout.workdir().map(Path::to_path_buf))
}

/// The branch part of the remote-tracking branch `name`: what is left after
/// its remote, whose own name may contain slashes.
fn branch_on_remote<'a>(repo: &Repository, name: &'a str) -> Option<&'a str> {
    let remotes = repo.remotes().ok()?;
    let remote = remotes
        .iter()
        .filter_map(|remote| remote.ok().flatten())
        .filter(|remote| {
            name.strip_prefix(remote)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|remote| remote.len());
    let branch = match remote {
        Some(remote) => &name[remote.len() + 1..],
        // Left behind by a remote that was removed.
        None => name.split_once('/')?.1,
    };
    (!branch.is_empty()).then_some(branch)
}

/// How a checkout went.
#[derive(Debug)]
pub(super) struct CheckedOut {
    pub(super) summary: Message,
    /// Uncommitted changes were stashed to get there and are in the stash list.
    pub(super) stashed: bool,
}

/// The `git checkout` that takes a checkout to a target.
struct CheckoutCommand {
    args: Vec<String>,
    /// Where HEAD is once it has worked: a branch, or the commit it is
    /// detached at.
    lands_on: Landing,
    summary: Message,
}

enum Landing {
    Branch(String),
    Commit(git2::Oid),
}

impl Landing {
    fn reached(&self, repo: &Repository) -> bool {
        match self {
            Landing::Branch(name) => head_branch_name(repo).is_ok_and(|head| head == *name),
            Landing::Commit(oid) => {
                repo.head_detached().unwrap_or(false)
                    && repo.head().ok().and_then(|head| head.target()) == Some(*oid)
            }
        }
    }
}

/// How to check `target` out in `repo`. `None` when it is the branch already
/// checked out there.
fn plan_checkout(repo: &Repository, target: &CheckoutTarget) -> Result<Option<CheckoutCommand>> {
    let detach = |oid: git2::Oid, summary: Message| CheckoutCommand {
        args: vec!["checkout".into(), "--detach".into(), oid.to_string()],
        lands_on: Landing::Commit(oid),
        summary,
    };
    let name = match target {
        CheckoutTarget::Commit(oid) => {
            let summary = msg!("git.checkout_commit.done", commit = target.label());
            return Ok(Some(detach(*oid, summary)));
        }
        CheckoutTarget::Tag(name) => {
            let oid = repo
                .revparse_single(&format!("refs/tags/{name}"))?
                .peel_to_commit()?
                .id();
            return Ok(Some(detach(oid, msg!("git.checkout_tag.done", tag = name))));
        }
        CheckoutTarget::Branch(name) => name,
    };

    let switch_to = |local: &str| -> Result<Option<CheckoutCommand>> {
        if head_branch_name(repo).is_ok_and(|current| current == local) {
            return Ok(None);
        }
        if let Some(path) = checkout_holding(repo, local) {
            return Err(failure(
                OperationFailure::BranchInOtherWorktree {
                    branch: local.to_string(),
                    path: path.clone(),
                },
                msg!(
                    "git.error.branch_in_worktree",
                    branch = local,
                    worktree = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                ),
            ));
        }
        Ok(Some(CheckoutCommand {
            args: vec!["checkout".into(), local.to_string(), "--".into()],
            lands_on: Landing::Branch(local.to_string()),
            summary: msg!("git.checkout_branch.done", branch = local),
        }))
    };

    if repo.find_branch(name, git2::BranchType::Local).is_ok() {
        return switch_to(name);
    }
    if repo.find_branch(name, git2::BranchType::Remote).is_err() {
        return Err(error(msg!("git.error.branch_not_found", branch = name)));
    }
    let Some(local) = branch_on_remote(repo, name) else {
        return Err(error(msg!(
            "git.error.invalid_remote_branch",
            branch = name
        )));
    };
    if let Ok(existing) = repo.find_branch(local, git2::BranchType::Local) {
        let tracks_it = existing.upstream().is_ok_and(
            |upstream| matches!(upstream.name(), Ok(Some(upstream)) if upstream == name),
        );
        if tracks_it {
            return switch_to(local);
        }
        return Err(error(msg!("git.error.local_branch_exists", branch = local)));
    }
    // git makes the branch only once the files are in place.
    Ok(Some(CheckoutCommand {
        args: vec![
            "checkout".into(),
            "--track".into(),
            "-b".into(),
            local.to_string(),
            format!("refs/remotes/{name}"),
            "--".into(),
        ],
        lands_on: Landing::Branch(local.to_string()),
        summary: msg!(
            "git.checkout_branch.done_tracking",
            branch = local,
            upstream = name
        ),
    }))
}

/// Check `target` out in `worktree_path`, carrying uncommitted changes over as
/// git does. When they collide with it nothing is touched and the error names
/// the files, unless `stash_changes` is set: then they are stashed first and
/// left in the stash list.
pub(super) fn checkout_in(
    worktree_path: &Path,
    target: &CheckoutTarget,
    stash_changes: bool,
) -> Result<CheckedOut> {
    let command = {
        let repo = Repository::open(worktree_path)?;
        ensure_nothing_in_progress(&repo, GitOperationKind::Checkout)?;
        plan_checkout(&repo, target)?
    };
    let Some(command) = command else {
        return Ok(CheckedOut {
            summary: msg!("git.checkout_branch.already_on", branch = target.label()),
            stashed: false,
        });
    };

    let blocked = match run_checkout(worktree_path, &command, target) {
        Ok(()) => {
            return Ok(CheckedOut {
                summary: command.summary,
                stashed: false,
            })
        }
        Err(blocked) => blocked,
    };
    let untracked = match super::failure::failure_of(&blocked) {
        Some(OperationFailure::LocalChangesInTheWay { untracked, .. }) if stash_changes => {
            untracked
        }
        _ => return Err(blocked),
    };
    let stash_message = format!("Before switching to {}", target.label());
    stash_save_in(worktree_path, Some(&stash_message), untracked)?;
    if let Err(cause) = run_checkout(worktree_path, &command, target) {
        // Not switched after all, so the changes belong back where they were.
        let popped = git_output(worktree_path, &["stash", "pop", "--index"])?;
        if !popped.status.success() {
            log::warn!(
                "Could not put the stashed changes back: {}",
                git_said(&popped)
            );
        }
        return Err(cause);
    }
    Ok(CheckedOut {
        summary: command.summary,
        stashed: true,
    })
}

fn run_checkout(
    worktree_path: &Path,
    command: &CheckoutCommand,
    target: &CheckoutTarget,
) -> Result<()> {
    let output = git_output(worktree_path, &command.args)?;
    if output.status.success() {
        return Ok(());
    }
    // A failing post-checkout hook makes git exit with an error although the
    // checkout is done.
    if command.lands_on.reached(&Repository::open(worktree_path)?) {
        log::warn!("post-checkout: {}", git_said(&output));
        return Ok(());
    }
    Err(refusal(
        worktree_path,
        &output,
        GitOperationKind::Checkout,
        Some(target),
    ))
}

#[cfg(test)]
mod tests {
    use super::super::failure::failure_of;
    use super::*;
    use rgitui_test_support::TempRepo;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = git_output(dir, args).unwrap();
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

    fn branch(name: &str) -> CheckoutTarget {
        CheckoutTarget::Branch(name.to_string())
    }

    fn head_name(dir: &Path) -> String {
        git(dir, &["branch", "--show-current"])
    }

    /// `main` with `shared.txt` and `mine.txt`; `other` changes `shared.txt`
    /// and adds `added.txt`.
    fn two_branches() -> TempRepo {
        let repo = TempRepo::init();
        repo.commit_file("mine.txt", "mine\n", "mine");
        repo.commit_file("shared.txt", "main\n", "shared");
        git(repo.path(), &["checkout", "-b", "other"]);
        repo.commit_file("shared.txt", "other\n", "change shared");
        repo.commit_file("added.txt", "added\n", "add added");
        git(repo.path(), &["checkout", "main"]);
        repo
    }

    #[test]
    fn a_change_the_branch_does_not_touch_is_carried_over() {
        let repo = two_branches();
        repo.write_file("mine.txt", "edited\n");

        checkout_in(repo.path(), &branch("other"), false).unwrap();

        assert_eq!(head_name(repo.path()), "other");
        assert_eq!(read(&repo, "mine.txt"), "edited\n");
        assert_eq!(read(&repo, "shared.txt"), "other\n");
    }

    #[test]
    fn a_colliding_change_stops_the_checkout_and_is_named() {
        let repo = two_branches();
        repo.write_file("shared.txt", "edited\n");
        repo.write_file("added.txt", "untracked\n");

        let error = checkout_in(repo.path(), &branch("other"), false).unwrap_err();

        assert_eq!(
            failure_of(&error),
            Some(OperationFailure::LocalChangesInTheWay {
                files: vec!["shared.txt".into(), "added.txt".into()],
                untracked: true,
                checkout: Some(branch("other")),
            })
        );
        assert!(
            error.to_string().starts_with("Checkout would overwrite"),
            "{error}"
        );
        assert_eq!(head_name(repo.path()), "main");
        assert_eq!(read(&repo, "shared.txt"), "edited\n");
        assert_eq!(read(&repo, "added.txt"), "untracked\n");
    }

    #[test]
    fn stashing_gets_past_a_collision_and_keeps_the_changes() {
        let repo = two_branches();
        repo.write_file("shared.txt", "edited\n");
        repo.write_file("added.txt", "untracked\n");

        let checked_out = checkout_in(repo.path(), &branch("other"), true).unwrap();

        assert!(checked_out.stashed);
        assert_eq!(head_name(repo.path()), "other");
        assert_eq!(read(&repo, "shared.txt"), "other\n");
        assert_eq!(read(&repo, "added.txt"), "added\n");
        assert!(git(repo.path(), &["stash", "list"]).contains("Before switching to other"));
    }

    #[test]
    fn nothing_is_stashed_when_the_changes_do_not_collide() {
        let repo = two_branches();
        repo.write_file("mine.txt", "edited\n");
        let checked_out = checkout_in(repo.path(), &branch("other"), true).unwrap();
        assert!(!checked_out.stashed);
        assert_eq!(read(&repo, "mine.txt"), "edited\n");
    }

    #[test]
    fn a_branch_open_in_another_worktree_is_refused_before_anything_changes() {
        let repo = two_branches();
        let linked = repo.path().join("..").join(format!(
            "{}-linked",
            repo.path().file_name().unwrap().to_string_lossy()
        ));
        git(
            repo.path(),
            &["worktree", "add", &linked.to_string_lossy(), "other"],
        );

        let error = checkout_in(repo.path(), &branch("other"), false).unwrap_err();
        // And the other way round, from the linked worktree.
        let from_linked = checkout_in(&linked, &branch("main"), false).unwrap_err();
        let status = git(repo.path(), &["status", "--porcelain"]);
        std::fs::remove_dir_all(&linked).unwrap();

        assert!(
            matches!(
                failure_of(&error),
                Some(OperationFailure::BranchInOtherWorktree { branch, .. }) if branch == "other"
            ),
            "{error}"
        );
        assert!(error.to_string().contains("-linked"), "{error}");
        assert!(
            matches!(
                failure_of(&from_linked),
                Some(OperationFailure::BranchInOtherWorktree { .. })
            ),
            "{from_linked}"
        );
        assert_eq!(status, "");
        assert_eq!(read(&repo, "shared.txt"), "main\n");
    }

    #[test]
    fn checking_out_the_current_branch_does_nothing() {
        let repo = two_branches();
        repo.write_file("shared.txt", "edited\n");
        let checked_out = checkout_in(repo.path(), &branch("main"), false).unwrap();
        assert_eq!(checked_out.summary.english(), "Already on 'main'");
        assert_eq!(read(&repo, "shared.txt"), "edited\n");
    }

    #[test]
    fn commits_and_tags_detach_the_head_of_that_worktree_only() {
        let repo = two_branches();
        git(repo.path(), &["tag", "v1", "other"]);
        let linked = repo.path().join("..").join(format!(
            "{}-detach",
            repo.path().file_name().unwrap().to_string_lossy()
        ));
        git(
            repo.path(),
            &["worktree", "add", "-b", "wt", &linked.to_string_lossy()],
        );
        let tagged = git(repo.path(), &["rev-parse", "v1"]);

        checkout_in(&linked, &CheckoutTarget::Tag("v1".into()), false).unwrap();
        let at_tag = git(&linked, &["rev-parse", "HEAD"]);
        checkout_in(&linked, &CheckoutTarget::Commit(repo.head_oid()), false).unwrap();
        let at_commit = git(&linked, &["rev-parse", "HEAD"]);
        let detached = head_name(&linked).is_empty();
        std::fs::remove_dir_all(&linked).unwrap();

        assert_eq!(at_tag, tagged);
        assert_eq!(at_commit, repo.head_oid().to_string());
        assert!(detached);
        assert_eq!(head_name(repo.path()), "main");
    }

    /// `two_branches` with `other` known only as the remote-tracking branch
    /// of a remote with a slash in its name.
    fn with_remote_branch() -> TempRepo {
        let repo = two_branches();
        git(repo.path(), &["remote", "add", "team/fork", "../nowhere"]);
        git(
            repo.path(),
            &["update-ref", "refs/remotes/team/fork/other", "other"],
        );
        git(repo.path(), &["branch", "-D", "other"]);
        repo
    }

    #[test]
    fn a_remote_branch_gets_a_local_branch_that_tracks_it() {
        let repo = with_remote_branch();
        checkout_in(repo.path(), &branch("team/fork/other"), false).unwrap();
        assert_eq!(head_name(repo.path()), "other");
        assert_eq!(
            git(repo.path(), &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "team/fork/other"
        );

        // Asking for the remote branch again is a switch to that branch.
        git(repo.path(), &["checkout", "main"]);
        checkout_in(repo.path(), &branch("team/fork/other"), false).unwrap();
        assert_eq!(head_name(repo.path()), "other");
    }

    #[test]
    fn a_refused_checkout_of_a_remote_branch_leaves_no_local_branch_behind() {
        let repo = with_remote_branch();
        repo.write_file("added.txt", "untracked\n");
        checkout_in(repo.path(), &branch("team/fork/other"), false).unwrap_err();
        assert_eq!(
            git(repo.path(), &["branch", "--format=%(refname:short)"]),
            "main"
        );
    }

    #[test]
    fn a_checkout_waits_for_a_stopped_merge() {
        let repo = two_branches();
        repo.write_file("shared.txt", "main again\n");
        git(
            repo.path(),
            &["-c", "commit.gpgsign=false", "commit", "-am", "again"],
        );
        assert!(!git_output(repo.path(), &["merge", "other"])
            .unwrap()
            .status
            .success());
        repo.write_file("shared.txt", "resolved\n");
        git(repo.path(), &["add", "."]);

        let error = checkout_in(repo.path(), &branch("other"), false).unwrap_err();

        assert!(error.to_string().contains("merge in progress"), "{error}");
        assert!(repo.path().join(".git/MERGE_HEAD").exists());
    }

    #[test]
    fn a_failing_post_checkout_hook_does_not_fail_the_checkout() {
        let repo = two_branches();
        super::super::hooks::test_hooks::install(repo.path(), "post-checkout", "exit 1");
        checkout_in(repo.path(), &branch("other"), false).unwrap();
        assert_eq!(head_name(repo.path()), "other");
    }

    #[test]
    fn every_form_of_refusal_is_read() {
        let checkout = "error: Your local changes to the following files would be overwritten by checkout:\n\
                        \tsrc/a b.rs\n\
                        Please commit your changes or stash them before you switch branches.\n\
                        error: The following untracked working tree files would be overwritten by checkout:\n\
                        \tnew.txt\n\
                        Please move or remove them before you switch branches.\nAborting\n";
        assert_eq!(
            Collisions::parse(checkout),
            Collisions {
                tracked: vec!["src/a b.rs".into()],
                untracked: vec!["new.txt".into()],
                index_dirty: false,
            }
        );
        for index_dirty in [
            "error: Your local changes to the following files would be overwritten by merge:\n  a b\nMerge with strategy ort failed.\n",
            "error: your local changes would be overwritten by cherry-pick.\nhint: commit your changes or stash them to proceed.\nfatal: cherry-pick failed\n",
        ] {
            assert_eq!(
                Collisions::parse(index_dirty),
                Collisions {
                    index_dirty: true,
                    ..Default::default()
                },
                "for {index_dirty:?}"
            );
        }
        assert!(Collisions::parse("fatal: invalid reference: x\n").is_empty());
    }
}
